//! Creating an Organisation with its first Owner, which an Extension does where there are many (ADR 0017).

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};

use super::{People, Role, email_problem, name_problem, normal_email, password_problem};
use crate::storage;

/// Who becomes the first Owner of a new Organisation.
#[derive(Clone, Debug)]
pub enum Owner {
    /// A new User, with these details, as first-run setup asks for them.
    New {
        name: String,
        email: String,
        password: String,
    },
    /// The User with this id, who may belong to other Organisations.
    User(i64),
}

/// What was created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    pub organisation_id: i64,
    /// The id that the addresses of its pages have, as `/o/<public_id>/`.
    pub public_id: String,
    /// The Owner's.
    pub user_id: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum CreateError {
    /// What was given for `field` cannot be used, for the reason in words.
    #[error("the {field} cannot be used: {problem}")]
    Problem {
        field: &'static str,
        problem: &'static str,
    },
    /// A User has the new Owner's email address already.
    #[error("a User has that email address already")]
    EmailTaken,
    #[error("there is no such User")]
    NoSuchUser,
    /// The installation holds one Organisation, and has it.
    #[error("this installation holds one Organisation, and has it")]
    OnlyOne,
    #[error(transparent)]
    Storage(#[from] storage::Error),
}

impl From<rusqlite::Error> for CreateError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

/// A User to be created, whose name, email address and password were checked, and the password hashed, so that creating
/// them takes no time on the writer.
pub struct NewUser {
    name: String,
    email: String,
    password_hash: String,
}

impl NewUser {
    /// As it is stored: trimmed, and in lower case.
    pub fn email(&self) -> &str {
        &self.email
    }
}

impl People {
    /// Checks the details of a new User and hashes the password, which takes a while, away from the writer.
    pub async fn new_user(
        &self,
        name: &str,
        email: &str,
        password: String,
    ) -> Result<NewUser, CreateError> {
        let (name, email) = (name.trim().to_owned(), normal_email(email));
        problem("name of the User", name_problem(&name))?;
        problem("email address", email_problem(&email))?;
        problem("password", password_problem(&password))?;
        let password_hash = self.passwords.hash(password).await;
        Ok(NewUser {
            name,
            email,
            password_hash,
        })
    }

    /// Creates an Organisation called `name`, with `owner` as its first Owner. Where the installation holds one, it
    /// works only while there is none.
    pub async fn create_organisation(
        &self,
        name: &str,
        owner: Owner,
        holds_many: bool,
    ) -> Result<Created, CreateError> {
        let name = checked_name(name)?;
        // Hashed before the writer is asked.
        let new = match &owner {
            Owner::New {
                name,
                email,
                password,
            } => Some(self.new_user(name, email, password.clone()).await?),
            Owner::User(_) => None,
        };
        let now = self.clock.now();
        let create = move |transaction: &Transaction<'_>| {
            let user = match (owner, new) {
                (Owner::User(id), _) => id,
                (Owner::New { .. }, new) => {
                    let new = new.expect("a new Owner was made");
                    create_user(transaction, &new, now)?
                }
            };
            create_organisation(transaction, &name, user, now, holds_many)
        };
        self.write(create).await
    }
}

/// `name`, trimmed, if it can be the name of an Organisation: the one rule that creating one follows for its name.
pub(crate) fn checked_name(name: &str) -> Result<String, CreateError> {
    let name = name.trim().to_owned();
    problem("name of the Organisation", name_problem(&name))?;
    Ok(name)
}

fn problem(field: &'static str, problem: Option<&'static str>) -> Result<(), CreateError> {
    match problem {
        Some(problem) => Err(CreateError::Problem { field, problem }),
        None => Ok(()),
    }
}

/// Creates `new` as part of a write, unless a User has the address, and returns their id.
pub(crate) fn create_user(
    transaction: &Transaction<'_>,
    new: &NewUser,
    now: Timestamp,
) -> Result<i64, CreateError> {
    let sql = "SELECT EXISTS (SELECT 1 FROM users WHERE email = ?1)";
    if transaction.query_row(sql, [&new.email], |row| row.get(0))? {
        return Err(CreateError::EmailTaken);
    }
    transaction.execute(
        "INSERT INTO users (name, email, password_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
        (
            &new.name,
            &new.email,
            &new.password_hash,
            now.as_millisecond(),
        ),
    )?;
    Ok(transaction.last_insert_rowid())
}

/// Creates an Organisation called `name`, checked, with the User with the id `user` as its Owner, as part of a write. Where
/// the installation does not hold many, only while there is none.
pub(crate) fn create_organisation(
    transaction: &Transaction<'_>,
    name: &str,
    user: i64,
    now: Timestamp,
    holds_many: bool,
) -> Result<Created, CreateError> {
    if !holds_many && super::organisation(transaction)?.is_some() {
        return Err(CreateError::OnlyOne);
    }
    let sql = "SELECT id FROM users WHERE id = ?1";
    let found = transaction.query_row(sql, [user], |row| row.get::<_, i64>(0));
    found.optional()?.ok_or(CreateError::NoSuchUser)?;
    let now = now.as_millisecond();
    transaction.execute(
        "INSERT INTO organisations (name, created_at) VALUES (?1, ?2)",
        (name, now),
    )?;
    let organisation_id = transaction.last_insert_rowid();
    transaction.execute(
        "INSERT INTO members (organisation_id, user_id, role, created_at) VALUES (?1, ?2, ?3, ?4)",
        (organisation_id, user, Role::Owner.stored(), now),
    )?;
    let sql = "SELECT public_id FROM organisations WHERE id = ?1";
    let public_id = transaction.query_row(sql, [organisation_id], |row| row.get(0))?;
    Ok(Created {
        organisation_id,
        public_id,
        user_id: user,
    })
}
