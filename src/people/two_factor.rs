//! 2FA (ADR 0010): codes from an authenticator app, as RFC 6238 has them, and ten recovery codes for when that is lost.
//!
//! Each code works once. Those from the app have only six digits, so [`Guesses`] limits how many wrong ones can be tried.
//! Recovery codes cannot be guessed, and have no limit. So a stranger who knows a User's password and keeps guessing
//! does not shut that User out, who has those.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use aws_lc_rs::hmac;
use data_encoding::BASE32_NOPAD;
use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::form_urlencoded;

use super::{
    People, Token, User,
    account::{AccountError, Holder, ProofError, Typed, Unproved},
};
use crate::storage::{self, timestamp};

/// For how many seconds an app shows a code.
const STEP: i64 = 30;

/// How long after the password the code can follow.
const TIME_FOR_CODE: Duration = Duration::from_secs(10 * 60);

/// How many recovery codes a User gets.
pub const RECOVERY_CODES: usize = 10;

/// What recovery codes are made of: 32 letters and digits that are not taken for each other.
const LETTERS: &[u8; 32] = b"23456789abcdefghijkmnpqrstuvwxyz";

/// How many of them one has. That makes 50 bits.
const RECOVERY_LENGTH: usize = 10;

/// What an authenticator app and Warder both know.
pub struct Key([u8; 20]);

impl Key {
    pub fn random() -> Self {
        let mut bytes = [0; 20];
        getrandom::fill(&mut bytes).expect("the system has random bytes");
        Self(bytes)
    }

    /// Reads what [`Key::text`] gave.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = BASE32_NOPAD.decode(text.as_bytes()).ok()?;
        bytes.try_into().ok().map(Self)
    }

    /// As apps take it.
    pub fn text(&self) -> String {
        BASE32_NOPAD.encode(&self.0)
    }

    /// The address in the QR code, which tells an app all it needs. What it does not say is what every app expects.
    pub fn address(&self, email: &str) -> String {
        let email: String = form_urlencoded::byte_serialize(email.as_bytes()).collect();
        let key = self.text();
        format!("otpauth://totp/Warder:{email}?secret={key}&issuer=Warder")
    }

    fn code(&self, step: i64) -> String {
        // The standard has SHA-1, and many apps know nothing else. It is safe in an HMAC.
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &self.0);
        let hash = hmac::sign(&key, &step.to_be_bytes());
        let hash = hash.as_ref();
        let start = usize::from(hash[hash.len() - 1] & 0xf);
        let part = [0, 1, 2, 3].map(|at| hash[start + at]);
        let number = u32::from_be_bytes(part) & 0x7fff_ffff;
        format!("{:06}", number % 1_000_000)
    }

    /// The step that `code` is for, if that is now, or the one before or after: clocks differ, and typing takes time.
    fn step_of(&self, code: &str, now: Timestamp) -> Option<i64> {
        let step = now.as_second().div_euclid(STEP);
        // The last first, so that a code that is for two of them does not work again.
        let mut steps = [step + 1, step, step - 1].into_iter();
        steps.find(|step| self.code(*step).as_bytes().ct_eq(code.as_bytes()).into())
    }
}

/// What a User has who uses 2FA.
pub struct TwoFactor {
    pub since: Timestamp,
    pub codes_left: i64,
}

/// Why someone was not signed in, although they had given the password.
pub enum CodeError {
    Unproved(Unproved),
    /// That was too long ago, or the password or 2FA has changed since. They have to start again.
    Ended,
    Storage(storage::Error),
}
from_storage!(CodeError);

impl From<ProofError> for CodeError {
    fn from(error: ProofError) -> Self {
        match error {
            ProofError::Unproved(why) => Self::Unproved(why),
            ProofError::Gone => Self::Ended,
            ProofError::Storage(error) => Self::Storage(error),
        }
    }
}

/// Browsers in which someone has given the right password, and no code yet, by what would be stored of their token. They
/// are in memory, as nothing is lost with them. Each took the hashing of a password, so there are never many.
#[derive(Clone, Default)]
pub(super) struct HalfSignedIn(Arc<Mutex<HashMap<[u8; 32], Half>>>);

#[derive(Clone)]
struct Half {
    user: i64,
    /// The hash that the password was checked against.
    checked: String,
    until: Timestamp,
}

impl HalfSignedIn {
    pub fn add(&self, user: i64, checked: String, now: Timestamp) -> Token {
        let token = Token::random();
        let until = now + TIME_FOR_CODE;
        let half = Half {
            user,
            checked,
            until,
        };
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, half| half.until > now);
        all.insert(token.stored(), half);
        token
    }

    fn find(&self, token: &Token, now: Timestamp) -> Option<Half> {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let found = all.get(&token.stored())?;
        (found.until > now).then(|| found.clone())
    }

    fn remove(&self, token: &Token) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.remove(&token.stored());
    }
}

/// How many wrong codes from an app were tried for each User since the last right one. After 5 there is a wait of a
/// minute, and after each further one it is twice as long, up to an hour. That leaves guessing a chance of about 1 in 10,000
/// in a day. They are in memory: only someone who can restart Warder can clear them.
#[derive(Clone, Default)]
pub(super) struct Guesses(Arc<Mutex<HashMap<i64, Tried>>>);

struct Tried {
    wrong: u32,
    last: Timestamp,
    wait_until: Timestamp,
}

const FREE_GUESSES: u32 = 5;
const FIRST_WAIT: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(60 * 60);
const FORGOTTEN_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

impl Guesses {
    /// Counts a code as wrong, before anyone looks whether it is, so that many that come at once are all counted.
    /// Returns `false` if it must not be looked at.
    fn count(&self, user: i64, email: &str, now: Timestamp) -> bool {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, tried| tried.last + FORGOTTEN_AFTER > now);
        let tried = all.entry(user).or_insert(Tried {
            wrong: 0,
            last: now,
            wait_until: now,
        });
        if tried.wait_until > now {
            return false;
        }
        tried.wrong += 1;
        tried.last = now;
        if let Some(further) = tried.wrong.checked_sub(FREE_GUESSES) {
            let wait = FIRST_WAIT.saturating_mul(2_u32.saturating_pow(further));
            tried.wait_until = now + wait.min(LONGEST_WAIT);
            let wrong = tried.wrong;
            tracing::warn!(email, wrong, "many codes for 2FA were tried");
        }
        true
    }

    fn forget(&self, user: i64) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.remove(&user);
    }
}

/// A code that someone typed, from their app or a recovery code.
pub(super) struct TypedCode {
    /// Without what people put between the parts.
    text: String,
    now: Timestamp,
    guesses: Guesses,
}

impl TypedCode {
    /// Uses the code up as part of a write, if it is one of the User with the id `user`. Returns whether they use 2FA:
    /// if not, they need no code.
    pub fn check(&self, transaction: &Transaction<'_>, user: i64) -> Result<bool, ProofError> {
        let found = transaction.query_row(
            "SELECT two_factor.secret, two_factor.last_step, users.email
            FROM two_factor JOIN users ON users.id = two_factor.user_id
            WHERE two_factor.user_id = ?1",
            [user],
            |row| Ok((Key(row.get(0)?), row.get(1)?, row.get(2)?)),
        );
        let found: Option<(Key, i64, String)> = found.optional()?;
        let Some((key, last_step, email)) = found else {
            return Ok(false);
        };
        let wrong = Err(ProofError::Unproved(Unproved::WrongCode));
        if self.text.len() == RECOVERY_LENGTH {
            let sql = "DELETE FROM recovery_codes WHERE user_id = ?1 AND code_hash = ?2";
            if transaction.execute(sql, (user, hash_of(&self.text)))? == 0 {
                return wrong;
            }
            tracing::info!(email, "a User used a recovery code");
            return Ok(true);
        }
        if !is_from_app(&self.text) {
            return wrong;
        }
        if !self.guesses.count(user, &email, self.now) {
            return Err(ProofError::Unproved(Unproved::TooManyCodes));
        }
        let Some(step) = key.step_of(&self.text, self.now) else {
            return wrong;
        };
        if step <= last_step {
            return Err(ProofError::Unproved(Unproved::UsedCode));
        }
        let sql = "UPDATE two_factor SET last_step = ?2 WHERE user_id = ?1";
        transaction.execute(sql, (user, step))?;
        self.guesses.forget(user);
        Ok(true)
    }
}

impl People {
    pub(super) fn typed_code(&self, typed: &str) -> TypedCode {
        TypedCode {
            text: plain(typed),
            now: self.clock.now(),
            guesses: self.guesses.clone(),
        }
    }

    /// Whether someone has given the right password in the browser with `token`, and the code can follow.
    pub fn awaits_code(&self, token: &Token) -> bool {
        self.half_signed_in.find(token, self.clock.now()).is_some()
    }

    /// Signs in whoever has given the password in the browser with the token `previous`, if `code` is theirs.
    ///
    /// The returned token takes its place.
    pub async fn sign_in_with_code(
        &self,
        code: &str,
        previous: &Token,
    ) -> Result<Token, CodeError> {
        let half = self.half_signed_in.find(previous, self.clock.now());
        let Half { user, checked, .. } = half.ok_or(CodeError::Ended)?;
        let code = self.typed_code(code);
        let sign_in = self.sign_in_to(previous);
        let now = self.clock.now();
        let finish = move |transaction: &Transaction<'_>| {
            // First, so that whoever knows an old password cannot use up the guesses.
            let sql = "SELECT EXISTS (SELECT 1 FROM users WHERE id = ?1 AND password_hash = ?2)";
            let unchanged: bool = transaction.query_row(sql, (user, checked), |row| row.get(0))?;
            if !unchanged || !code.check(transaction, user)? {
                return Err(CodeError::Ended);
            }
            let sql = "UPDATE two_factor SET signed_in_at = ?2 WHERE user_id = ?1";
            transaction.execute(sql, (user, now.as_millisecond()))?;
            Ok(sign_in(transaction, user)?)
        };
        let token = self.write(finish).await?;
        self.half_signed_in.remove(previous);
        Ok(token)
    }

    /// The 2FA of `user`, if they use it.
    pub async fn two_factor(&self, user: &User) -> Result<Option<TwoFactor>, storage::Error> {
        let user = user.id;
        let find = move |transaction: &Transaction<'_>| {
            let found = transaction.query_row(
                "SELECT since, (SELECT count(*) FROM recovery_codes AS codes
                    WHERE codes.user_id = two_factor.user_id)
                FROM two_factor
                WHERE user_id = ?1",
                [user],
                |row| {
                    Ok(TwoFactor {
                        since: timestamp(0, row.get(0)?)?,
                        codes_left: row.get(1)?,
                    })
                },
            );
            Ok(found.optional()?)
        };
        self.storage.read(find).await
    }

    /// Turns 2FA on for `user` with an app that has `key`, if `password` is theirs and `code` shows that the app has it.
    /// Returns their recovery codes.
    ///
    /// The password is asked as for any other change to how they sign in, so that whoever finds a browser signed in cannot
    /// shut them out with an app of their own. It ends all their sessions but the one with `token`: none of them was
    /// started with a code. If they use 2FA already, it does nothing and returns `None`, because replacing it would have to
    /// ask for more.
    pub async fn turn_on_2fa(
        &self,
        user: &User,
        password: String,
        key: Key,
        code: &str,
        token: &Token,
    ) -> Result<Option<Vec<String>>, AccountError> {
        let now = self.clock.now();
        let step = key.step_of(&plain(code), now);
        // Without a code, as they use no 2FA yet: the one from the new app is checked against its key here.
        let proof = self.prove(
            user,
            Typed {
                password,
                code: String::new(),
            },
        );
        let proof = proof.await?;
        let step = step.ok_or(AccountError::Unproved(Unproved::WrongCode))?;
        let (user, token) = (user.id, token.stored());
        let guesses = self.guesses.clone();
        let turn_on = move |transaction: &Transaction<'_>| {
            let sql = "SELECT EXISTS (SELECT 1 FROM two_factor WHERE user_id = ?1)";
            if transaction.query_row(sql, [user], |row| row.get(0))? {
                return Ok(None);
            }
            let Holder { email, .. } = proof.holder(transaction)?;
            transaction.execute(
                "INSERT INTO two_factor (user_id, secret, last_step, since) VALUES (?1, ?2, ?3, ?4)",
                (user, key.0, step, now.as_millisecond()),
            )?;
            let codes = replace_codes(transaction, user)?;
            let sql = "DELETE FROM sessions WHERE user_id = ?1 AND token_hash <> ?2";
            transaction.execute(sql, (user, token))?;
            // Those were for another app.
            guesses.forget(user);
            Ok::<_, AccountError>(Some((codes, email)))
        };
        let Some((codes, email)) = self.write(turn_on).await? else {
            return Ok(None);
        };
        tracing::info!(email, "a User turned on 2FA");
        Ok(Some(codes))
    }

    /// Gives `user` new recovery codes, if what they `typed` is right. Those from before stop working. Returns `None` if
    /// they do not use 2FA.
    pub async fn renew_recovery_codes(
        &self,
        user: &User,
        typed: Typed,
    ) -> Result<Option<Vec<String>>, AccountError> {
        let proof = self.prove(user, typed).await?;
        let renew = move |transaction: &Transaction<'_>| {
            let found = proof.holder(transaction)?;
            let sql = "SELECT EXISTS (SELECT 1 FROM two_factor WHERE user_id = ?1)";
            if !transaction.query_row(sql, [found.user], |row| row.get(0))? {
                return Ok(None);
            }
            let codes = replace_codes(transaction, found.user)?;
            Ok::<_, AccountError>(Some((codes, found.email)))
        };
        let Some((codes, email)) = self.storage.write(renew).await? else {
            return Ok(None);
        };
        tracing::info!(email, "a User made new recovery codes");
        Ok(Some(codes))
    }

    /// Turns off the 2FA of `user`, if what they `typed` is right.
    pub async fn turn_off_2fa(&self, user: &User, typed: Typed) -> Result<(), AccountError> {
        let proof = self.prove(user, typed).await?;
        let turn_off = move |transaction: &Transaction<'_>| {
            let found = proof.holder(transaction)?;
            turn_off(transaction, found.user)?;
            Ok::<_, AccountError>(found.email)
        };
        let email = self.write(turn_off).await?;
        tracing::info!(email, "a User turned off their 2FA");
        Ok(())
    }
}

/// Turns a User's 2FA off, and ends their recovery codes. Returns whether they used it. Only for [`People::write`], because
/// their Organisation may require it.
pub(crate) fn turn_off(transaction: &Transaction<'_>, user: i64) -> rusqlite::Result<bool> {
    let sql = "DELETE FROM two_factor WHERE user_id = ?1";
    Ok(transaction.execute(sql, [user])? > 0)
}

/// Gives a User new recovery codes instead of those they have, and returns them as they are shown.
fn replace_codes(transaction: &Transaction<'_>, user: i64) -> rusqlite::Result<Vec<String>> {
    transaction.execute("DELETE FROM recovery_codes WHERE user_id = ?1", [user])?;
    let mut add =
        transaction.prepare("INSERT INTO recovery_codes (user_id, code_hash) VALUES (?1, ?2)")?;
    let codes = (0..RECOVERY_CODES).map(|_| {
        let mut bytes = [0; RECOVERY_LENGTH];
        getrandom::fill(&mut bytes).expect("the system has random bytes");
        let letters = bytes.map(|byte| char::from(LETTERS[usize::from(byte) % LETTERS.len()]));
        let code: String = letters.into_iter().collect();
        add.execute((user, hash_of(&code)))?;
        let (start, end) = code.split_at(RECOVERY_LENGTH / 2);
        Ok(format!("{start}-{end}"))
    });
    codes.collect()
}

fn hash_of(recovery_code: &str) -> [u8; 32] {
    Sha256::digest(format!("warder recovery code {recovery_code}")).into()
}

/// A code without spaces and dashes, and in lower case.
fn plain(typed: &str) -> String {
    let letters = typed.chars().filter(|it| !it.is_whitespace() && *it != '-');
    letters.flat_map(char::to_lowercase).collect()
}

fn is_from_app(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit())
}
