use std::sync::Arc;

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use tokio::{sync::Semaphore, task::spawn_blocking};

/// Hashes passwords with Argon2id, one at a time: each takes 19 MB of memory while it runs.
#[derive(Clone)]
pub struct Passwords(Arc<Semaphore>);

/// Checked for an email address nobody has, so that the answer takes as long as for a real one.
/// It asks for the same work as [`hash`], and no password is known to match it.
const NOBODYS: &str = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

impl Passwords {
    pub fn new() -> Self {
        Self(Arc::new(Semaphore::new(1)))
    }

    pub async fn hash(&self, password: String) -> String {
        self.alone(move || hash(&password)).await
    }

    /// Whether `password` is the one behind `stored`. Without a `stored` one it never is.
    pub async fn is_right(&self, password: String, stored: Option<String>) -> bool {
        let check = move || {
            let against = stored.as_deref().unwrap_or(NOBODYS);
            let against = PasswordHash::new(against).expect("Warder stored this hash");
            let matches = Argon2::default().verify_password(password.as_bytes(), &against);
            matches.is_ok() && stored.is_some()
        };
        self.alone(check).await
    }

    async fn alone<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> T {
        let turn = Arc::clone(&self.0).acquire_owned().await;
        let working = spawn_blocking(move || {
            // Kept until the work ends, even if the one who asked has gone.
            let _turn = turn;
            work()
        });
        working.await.expect("hashing does not panic")
    }
}

/// The defaults are Argon2id with 19 MiB, two passes and one lane, and a random salt.
fn hash(password: &str) -> String {
    let hash = Argon2::default().hash_password(password.as_bytes());
    hash.expect("the defaults are valid").to_string()
}
