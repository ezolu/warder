//! Who may use Warder: the Organisation, its Members, and the Users who sign in.

/// Lets `?` turn an error of the database into the `Storage` of each of these errors.
macro_rules! from_storage {
    ($($error:ident),*) => {$(
        impl From<storage::Error> for $error {
            fn from(error: storage::Error) -> Self {
                Self::Storage(error)
            }
        }

        impl From<rusqlite::Error> for $error {
            fn from(error: rusqlite::Error) -> Self {
                Self::Storage(error.into())
            }
        }
    )*};
}

mod account;
mod address_changes;
mod guesses;
mod invitations;
mod members;
mod organisations;
mod password;
mod password_links;
mod sending;
mod setup_code;
mod token;
mod two_factor;

use std::{sync::Arc, time::Duration};

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction, types::Type};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

pub use self::{
    account::{AccountError, MemberProof, ProofError, Typed, Unproved},
    address_changes::{AddressChange, AwaitedChange, MoveError},
    invitations::{Invitation, InviteError, Invited, JoinError, JoinProblems, Offer, Way},
    members::{LeaveError, ManageError},
    organisations::{CreateError, Created, NewUser, Owner},
    password_links::{Purpose, SetPasswordError},
    sending::Delivery,
    setup_code::{InvalidSetupCode, SetupCode},
    token::{Token, hex},
    two_factor::{CodeError, Key, RECOVERY_CODES, TwoFactor},
};
use self::{
    guesses::{Guess, Guesses, Steps},
    password::Passwords,
    sending::UnderWay,
    two_factor::{CODES, HalfSignedIn},
};
pub(crate) use self::{
    invitations::{Which, accept, note_made, offers_to},
    organisations::{checked_name, create_organisation, create_user},
    two_factor::turn_off,
};
use crate::{
    Clock,
    extension::{self, Extension},
    storage::{self, Storage, timestamp},
};

/// How long someone stays signed in.
pub const SESSION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The longest name of a person, an Organisation or a Project, in characters.
pub const LONGEST_NAME: usize = 100;

/// In characters.
pub const SHORTEST_PASSWORD: usize = 12;

/// The longest password that is hashed, in bytes.
const LONGEST_PASSWORD: usize = 1024;

/// What a Member may do across the whole Organisation. Each Role may do all that those before it
/// may, so they can be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Viewer,
    Contributor,
    Admin,
    Owner,
}

impl Role {
    pub const ALL: [Self; 4] = [Self::Viewer, Self::Contributor, Self::Admin, Self::Owner];

    /// As pages show it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Viewer => "Viewer",
            Self::Contributor => "Contributor",
            Self::Admin => "Admin",
            Self::Owner => "Owner",
        }
    }

    /// As the database has it.
    pub fn stored(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Contributor => "contributor",
            Self::Admin => "admin",
            Self::Owner => "owner",
        }
    }

    /// The Role that the database or a form calls `stored`.
    pub fn parse(stored: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.stored() == stored)
    }
}

#[derive(Clone, Debug)]
pub struct Organisation {
    pub id: i64,
    /// Its id in the addresses of its pages, where there are many Organisations (ADR 0019). It never changes.
    pub public_id: String,
    pub name: String,
    /// Whether every Member needs 2FA.
    pub requires_2fa: bool,
}

/// A person's sign-in.
#[derive(Clone, Debug)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub uses_2fa: bool,
}

/// A User's place in an Organisation.
#[derive(Clone, Debug)]
pub struct Member {
    /// Never given to anyone else, also when they have left.
    pub id: i64,
    pub user: User,
    pub organisation: Organisation,
    pub role: Role,
}

impl Member {
    /// Whether they have to set up 2FA before they may do anything else.
    pub fn must_set_up_2fa(&self) -> bool {
        self.organisation.requires_2fa && !self.user.uses_2fa
    }
}

/// A User who is signed in, as they are at this request.
#[derive(Clone, Debug)]
pub struct Session {
    pub user: User,
    /// The Member that the request acts as: in an installation with one Organisation, the one they joined first, and
    /// otherwise the one of the Organisation in the address. `None` for a User who belongs to no Organisation, and
    /// outside any Organisation.
    pub member: Option<Member>,
    /// Each of the User's places, in the order in which they joined.
    pub memberships: Vec<Member>,
    pub expires_at: Timestamp,
}

/// What first-run setup asks for.
pub struct Setup {
    /// The [`SetupCode`], as it was typed.
    pub code: String,
    pub organisation: String,
    pub name: String,
    pub email: String,
    pub password: String,
}

/// What is wrong with each part of a [`Setup`], in words for the person who typed it.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct SetupProblems {
    pub code: Option<&'static str>,
    pub organisation: Option<&'static str>,
    pub name: Option<&'static str>,
    pub email: Option<&'static str>,
    pub password: Option<&'static str>,
}

pub enum SetupError {
    Problems(SetupProblems),
    /// There is an Organisation already.
    Closed,
    Storage(storage::Error),
}

impl From<storage::Error> for SetupError {
    fn from(error: storage::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<rusqlite::Error> for SetupError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

#[derive(Clone)]
pub struct People {
    storage: Storage,
    clock: Clock,
    passwords: Passwords,
    /// How many writes there were. See [`People::changes`].
    changes: Arc<watch::Sender<u64>>,
    under_way: UnderWay,
    half_signed_in: HalfSignedIn,
    /// Wrong codes from apps, for each User.
    guesses: Guesses<i64>,
    /// Wrong passwords, for each email address that someone tried to sign in with.
    wrong_passwords: Guesses<Address>,
    extension: Arc<dyn Extension>,
    setup_code: SetupCode,
}

/// What came of an attempt to sign in.
pub enum SigningIn {
    /// The token takes the place of the browser's.
    SignedIn(Token),
    /// They use 2FA, and [`People::sign_in_with_code`] has to follow. Until then the token, which takes the place of the
    /// browser's, opens nothing.
    NeedsCode(Token),
    /// The email address or the password is wrong.
    Wrong,
    /// There were so many wrong passwords for the email address that this one was not looked at.
    TooManyWrong,
    /// So many were signing in at once that this one was not looked at.
    Busy,
}

/// How many wrong passwords may be tried for an email address, whether or not a User has it, since the last right one.
/// After 10 there is a wait of a minute, and after each further one it is twice as long, up to a quarter of an hour: about
/// a hundred guesses in a day. The wait is short so that whoever makes a User wait by guessing does not shut them out for
/// long, and a new password through a link ends it at once.
const PASSWORDS: Steps = Steps {
    free: 10,
    first: Duration::from_secs(60),
    longest: Duration::from_secs(15 * 60),
    // About 7 MB at most. Anyone can try any address, but each that is counted costs them a hash.
    room: 100_000,
};

/// An email address, as [`PASSWORDS`] counts it: a hash of the one that was typed, written as Warder stores it, so that
/// the count takes the same room for any.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Address([u8; 16]);

impl Address {
    fn of(email: &str) -> Self {
        let hash = Sha256::digest(normal_email(email).as_bytes());
        let mut first = [0; 16];
        first.copy_from_slice(&hash[..16]);
        Self(first)
    }
}

impl People {
    pub fn new(storage: Storage, clock: Clock, extension: Arc<dyn Extension>) -> Self {
        let passwords = Passwords::new();
        Self {
            storage,
            clock,
            passwords,
            changes: Arc::default(),
            under_way: UnderWay::default(),
            half_signed_in: HalfSignedIn::default(),
            guesses: Guesses::new(&CODES),
            wrong_passwords: Guesses::new(&PASSWORDS),
            extension,
            setup_code: SetupCode::random(),
        }
    }

    /// Has first-run setup ask for `setup_code`, which the Operator set, and not for one that is made up at each start.
    pub fn with_setup_code(self, setup_code: SetupCode) -> Self {
        Self { setup_code, ..self }
    }

    /// Whether `member` is an Operator, who runs the installation (ADR 0018). Everything that is the Operator's asks this,
    /// and nothing else, so that an Extension can answer it. In Warder's own binary, every Owner is one. Where the
    /// Extension says that Operators use 2FA, one who does not, as the request found them, is none.
    pub fn is_operator(&self, member: &Member) -> bool {
        let asked = extension::Member {
            user_id: member.user.id,
            organisation_id: member.organisation.id,
            role: member.role,
        };
        is_operator(self.extension.as_ref(), &asked, member.user.uses_2fa)
    }

    /// Whether the installation holds many Organisations (ADR 0017).
    pub fn holds_many(&self) -> bool {
        self.extension.organisations().are_many()
    }

    /// Runs `work` as [`Storage::write`] does. Everything that could end a session, or change who is a Member
    /// with which Role, or who has to set up 2FA, has to be written with this.
    async fn write<T, E>(
        &self,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<storage::Error> + Send + 'static,
    {
        let changes = self.changes.clone();
        let tell = move |_: &T| changes.send_modify(|count| *count += 1);
        self.storage.write_then(work, tell).await
    }

    /// Tells whoever waits for [`People::changes`] to ask again, after a change that was not written with
    /// [`People::write`], such as closing an Organisation, whose pages are then shut to every Member.
    pub(crate) fn may_have_changed(&self) {
        self.changes.send_modify(|count| *count += 1);
    }

    /// A number that changes whenever a session may have ended, or a Member, their Role or whether they
    /// have to set up 2FA may have changed.
    /// Whoever was let in and stays can wait for that, and ask again.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// The one Organisation, or `None` until first-run setup has made it.
    pub async fn organisation(&self) -> Result<Option<Organisation>, storage::Error> {
        self.storage.read(organisation).await
    }

    /// The code that first-run setup asks for, or `None` once there is nothing to set up.
    pub async fn setup_code(&self) -> Result<Option<&str>, storage::Error> {
        let is_set_up = self.holds_many() || self.organisation().await?.is_some();
        Ok((!is_set_up).then(|| self.setup_code.shown()))
    }

    /// Creates the Organisation and its first Owner, and signs them in. It works once.
    ///
    /// `previous` is the browser's token until now, and the returned one takes its place.
    pub async fn set_up(&self, setup: Setup, previous: &Token) -> Result<Token, SetupError> {
        let setup = setup
            .checked(&self.setup_code)
            .map_err(SetupError::Problems)?;
        // Asked again below, where nobody can come in between. This saves hashing for nothing.
        if self.organisation().await?.is_some() {
            return Err(SetupError::Closed);
        }
        let password_hash = self.passwords.hash(setup.password).await;
        let sign_in = self.sign_in_to(previous);
        let now = self.clock.now().as_millisecond();
        let create = move |transaction: &Transaction<'_>| {
            if organisation(transaction)?.is_some() {
                return Err(SetupError::Closed);
            }
            transaction.execute(
                "INSERT INTO organisations (name, created_at) VALUES (?1, ?2)",
                (setup.organisation, now),
            )?;
            let organisation = transaction.last_insert_rowid();
            transaction.execute(
                "INSERT INTO users (name, email, password_hash, created_at)
                VALUES (?1, ?2, ?3, ?4)",
                (setup.name, setup.email, password_hash, now),
            )?;
            let user = transaction.last_insert_rowid();
            transaction.execute(
                "INSERT INTO members (organisation_id, user_id, role, created_at)
                VALUES (?1, ?2, ?3, ?4)",
                (organisation, user, Role::Owner.stored(), now),
            )?;
            Ok(sign_in(transaction, user)?)
        };
        self.write(create).await
    }

    /// Signs a User in, or asks for a code if they use 2FA.
    ///
    /// `previous` is the browser's token until now.
    pub async fn sign_in(
        &self,
        email: &str,
        password: String,
        previous: &Token,
    ) -> Result<SigningIn, storage::Error> {
        if password.len() > LONGEST_PASSWORD {
            return Ok(SigningIn::Wrong);
        }
        // Both before the password is hashed, so that neither a flood nor a wait costs a hash.
        let Some(place) = self.passwords.place_for_anyone() else {
            return Ok(SigningIn::Busy);
        };
        let address = Address::of(email);
        match self.wrong_passwords.count(&address, self.clock.now()) {
            Guess::Wait => return Ok(SigningIn::TooManyWrong),
            Guess::LookAndWarn(wrong) => {
                tracing::warn!(
                    wrong,
                    "many wrong passwords were tried for one email address"
                );
            }
            Guess::Look => {}
        }
        let email = normal_email(email);
        let find = move |transaction: &Transaction<'_>| {
            let sql = "SELECT id, password_hash FROM users WHERE email = ?1";
            let found = transaction.query_row(sql, [email], |row| Ok((row.get(0)?, row.get(1)?)));
            Ok::<Option<(i64, String)>, storage::Error>(found.optional()?)
        };
        let (user, stored) = self.storage.read(find).await?.unzip();
        let is_right = self.passwords.is_right(password, stored.clone()).await;
        drop(place);
        let (Some(user), Some(checked), true) = (user, stored, is_right) else {
            return Ok(SigningIn::Wrong);
        };
        let sign_in = self.sign_in_to(previous);
        let (half_signed_in, now) = (self.half_signed_in.clone(), self.clock.now());
        let previous = previous.stored();
        let start = move |transaction: &Transaction<'_>| {
            // The User may have gone, or changed their password, while it was being checked.
            let found = transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM two_factor WHERE user_id = users.id)
                FROM users WHERE id = ?1 AND password_hash = ?2",
                (user, &checked),
                |row| row.get(0),
            );
            Ok::<_, storage::Error>(match found.optional()? {
                None => SigningIn::Wrong,
                Some(false) => SigningIn::SignedIn(sign_in(transaction, user)?),
                Some(true) => {
                    let sql = "DELETE FROM sessions WHERE token_hash = ?1";
                    transaction.execute(sql, [previous])?;
                    let token = half_signed_in.add(user, checked, now);
                    SigningIn::NeedsCode(token)
                }
            })
        };
        let signing_in = self.write(start).await?;
        if !matches!(signing_in, SigningIn::Wrong) {
            self.wrong_passwords.forget(&address);
        }
        Ok(signing_in)
    }

    /// What starts a session for a User, as part of a write. It ends the one `previous` had, and
    /// clears away those that have expired.
    fn sign_in_to(
        &self,
        previous: &Token,
    ) -> impl FnOnce(&Transaction<'_>, i64) -> rusqlite::Result<Token> + Send + use<> {
        let previous = previous.clone();
        let now = self.clock.now();
        move |transaction, user| start_session(transaction, user, &previous, now)
    }

    /// Who is signed in with `token` now, with the Role they have now.
    pub async fn session(&self, token: &Token) -> Result<Option<Session>, storage::Error> {
        let token = token.stored();
        let now = self.clock.now().as_millisecond();
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT users.id, users.name, users.email, sessions.expires_at,
                    EXISTS (SELECT 1 FROM two_factor WHERE user_id = users.id)
                FROM sessions
                JOIN users ON users.id = sessions.user_id
                WHERE sessions.token_hash = ?1 AND sessions.expires_at > ?2",
            )?;
            let found = query.query_row((token, now), |row| {
                let user = User {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    email: row.get(2)?,
                    uses_2fa: row.get(4)?,
                };
                Ok((user, timestamp(3, row.get(3)?)?))
            });
            let Some((user, expires_at)) = found.optional()? else {
                return Ok(None);
            };
            let mut query = transaction.prepare_cached(
                "SELECT members.id, members.role, organisations.id, organisations.public_id, organisations.name,
                    organisations.requires_2fa
                FROM members
                JOIN organisations ON organisations.id = members.organisation_id
                WHERE members.user_id = ?1
                ORDER BY members.id",
            )?;
            let memberships = query.query_map([user.id], |row| {
                Ok(Member {
                    id: row.get(0)?,
                    user: user.clone(),
                    organisation: Organisation {
                        id: row.get(2)?,
                        public_id: row.get(3)?,
                        name: row.get(4)?,
                        requires_2fa: row.get(5)?,
                    },
                    role: role(row, 1)?,
                })
            })?;
            let memberships: Vec<Member> = memberships.collect::<Result<_, _>>()?;
            Ok(Some(Session {
                member: memberships.first().cloned(),
                user,
                memberships,
                expires_at,
            }))
        };
        self.storage.read(find).await
    }

    pub async fn sign_out(&self, token: &Token) -> Result<(), storage::Error> {
        let token = token.stored();
        let end = move |transaction: &Transaction<'_>| {
            transaction.execute("DELETE FROM sessions WHERE token_hash = ?1", [token])?;
            Ok(())
        };
        self.write(end).await
    }
}

impl Setup {
    /// What to store, or what is wrong with it.
    fn checked(self, code: &SetupCode) -> Result<Self, SetupProblems> {
        let checked = Self {
            code: self.code,
            organisation: self.organisation.trim().to_owned(),
            name: self.name.trim().to_owned(),
            email: normal_email(&self.email),
            password: self.password,
        };
        let is_right = code.is(&checked.code);
        let problems = SetupProblems {
            code: (!is_right).then_some(
                "This is not the setup code. A restart can change it: run “sudo warder setup-code” on the server to \
                see it, or “warder setup-code” in its container.",
            ),
            organisation: name_problem(&checked.organisation),
            name: name_problem(&checked.name),
            email: email_problem(&checked.email),
            password: password_problem(&checked.password),
        };
        if problems == SetupProblems::default() {
            Ok(checked)
        } else {
            Err(problems)
        }
    }
}

/// Starts a session for the User with the id `user`, as part of a write, and returns its token. It ends the one that the
/// browser's token `previous` had, and clears away those that have expired.
pub(crate) fn start_session(
    transaction: &Transaction<'_>,
    user: i64,
    previous: &Token,
    now: Timestamp,
) -> rusqlite::Result<Token> {
    transaction.execute(
        "DELETE FROM sessions WHERE token_hash = ?1 OR expires_at <= ?2",
        (previous.stored(), now.as_millisecond()),
    )?;
    let token = Token::random();
    transaction.execute(
        "INSERT INTO sessions (token_hash, user_id, expires_at) VALUES (?1, ?2, ?3)",
        (token.stored(), user, (now + SESSION).as_millisecond()),
    )?;
    Ok(token)
}

fn organisation(transaction: &Transaction<'_>) -> Result<Option<Organisation>, storage::Error> {
    let sql = "SELECT id, name, requires_2fa, public_id FROM organisations ORDER BY id LIMIT 1";
    let found = transaction.query_row(sql, [], |row| {
        Ok(Organisation {
            id: row.get(0)?,
            public_id: row.get(3)?,
            name: row.get(1)?,
            requires_2fa: row.get(2)?,
        })
    });
    Ok(found.optional()?)
}

pub(crate) fn role(row: &Row<'_>, column: usize) -> rusqlite::Result<Role> {
    let stored: String = row.get(column)?;
    Role::parse(&stored).ok_or_else(|| {
        let error = format!("unknown Role {stored}").into();
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, error)
    })
}

/// An email address as it is stored, however it was typed.
pub fn normal_email(email: &str) -> String {
    email.trim().to_lowercase()
}

/// What is wrong with the name of a person, an Organisation or a Project, if anything.
pub fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("Enter a name.")
    } else if name.chars().count() > LONGEST_NAME {
        Some("Use at most 100 characters.")
    } else if name.chars().any(char::is_control) {
        Some("Use only ordinary characters.")
    } else {
        None
    }
}

/// What is wrong with an email address, if anything.
pub fn email_problem(email: &str) -> Option<&'static str> {
    let unusual = |character: char| character.is_whitespace() || character.is_control();
    let valid = email.len() <= 254
        && !email.contains(unusual)
        && matches!(email.rsplit_once('@'), Some((user, host)) if !user.is_empty() && !host.is_empty());
    (!valid).then_some("Enter an email address, such as name@example.com.")
}

fn password_problem(password: &str) -> Option<&'static str> {
    if password.chars().count() < SHORTEST_PASSWORD {
        Some("Use at least 12 characters.")
    } else if password.len() > LONGEST_PASSWORD {
        Some("This password is too long.")
    } else {
        None
    }
}

/// Whether `member`, who uses 2FA if `uses_2fa`, is an Operator, as `extension` says. [`People::is_operator`] asks it, and
/// so does an Extension's job, which has no request, for one it kept.
pub(crate) fn is_operator(
    extension: &dyn Extension,
    member: &extension::Member,
    uses_2fa: bool,
) -> bool {
    if extension.operators_use_two_factor() && !uses_2fa {
        return false;
    }
    extension.is_operator(member)
}
