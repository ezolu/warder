//! Creating an Organisation with its first Owner, which an Extension does where there are many (ADR 0017).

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

impl People {
    /// Creates an Organisation called `name`, with `owner` as its first Owner. Where the installation holds one, it
    /// works only while there is none.
    pub async fn create_organisation(
        &self,
        name: &str,
        owner: Owner,
        holds_many: bool,
    ) -> Result<Created, CreateError> {
        let problem = |field, problem: Option<&'static str>| match problem {
            Some(problem) => Err(CreateError::Problem { field, problem }),
            None => Ok(()),
        };
        let name = name.trim().to_owned();
        problem("name of the Organisation", name_problem(&name))?;
        let owner = match owner {
            Owner::New {
                name,
                email,
                password,
            } => {
                let (name, email) = (name.trim().to_owned(), normal_email(&email));
                problem("name of the Owner", name_problem(&name))?;
                problem("email address", email_problem(&email))?;
                problem("password", password_problem(&password))?;
                let password_hash = self.passwords.hash(password).await;
                Owner::New {
                    name,
                    email,
                    password: password_hash,
                }
            }
            existing => existing,
        };
        let now = self.clock.now().as_millisecond();
        let create = move |transaction: &Transaction<'_>| {
            if !holds_many && super::organisation(transaction)?.is_some() {
                return Err(CreateError::OnlyOne);
            }
            let user = match owner {
                Owner::New {
                    name,
                    email,
                    password: password_hash,
                } => {
                    let sql = "SELECT EXISTS (SELECT 1 FROM users WHERE email = ?1)";
                    if transaction.query_row(sql, [&email], |row| row.get(0))? {
                        return Err(CreateError::EmailTaken);
                    }
                    transaction.execute(
                        "INSERT INTO users (name, email, password_hash, created_at)
                        VALUES (?1, ?2, ?3, ?4)",
                        (name, email, password_hash, now),
                    )?;
                    transaction.last_insert_rowid()
                }
                Owner::User(id) => {
                    let sql = "SELECT id FROM users WHERE id = ?1";
                    let found = transaction.query_row(sql, [id], |row| row.get(0));
                    found.optional()?.ok_or(CreateError::NoSuchUser)?
                }
            };
            transaction.execute(
                "INSERT INTO organisations (name, created_at) VALUES (?1, ?2)",
                (name, now),
            )?;
            let organisation_id = transaction.last_insert_rowid();
            transaction.execute(
                "INSERT INTO members (organisation_id, user_id, role, created_at)
                VALUES (?1, ?2, ?3, ?4)",
                (organisation_id, user, Role::Owner.stored(), now),
            )?;
            let sql = "SELECT public_id FROM organisations WHERE id = ?1";
            let public_id = transaction.query_row(sql, [organisation_id], |row| row.get(0))?;
            Ok(Created {
                organisation_id,
                public_id,
                user_id: user,
            })
        };
        self.write(create).await
    }
}
