use std::sync::Arc;

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    task::spawn_blocking,
};

/// Hashes passwords with Argon2id, one at a time: each takes 19 MB of memory while it runs.
///
/// Anyone can ask to sign in, so only a few such checks may wait for the turn at once, each with an [`AnyonesPlace`].
/// The rest are answered at once, so that a flood of them cannot delay what Users do with their own passwords.
#[derive(Clone)]
pub struct Passwords {
    turn: Arc<Semaphore>,
    for_anyone: Arc<Semaphore>,
}

/// How many checks for anyone, who has not shown who they are, may wait for the turn or have it at once. A User's own
/// work waits behind at most these, each of which takes a few tens of milliseconds on a small server.
const ANYONE_AT_ONCE: usize = 4;

/// A place for a check for anyone, until it is dropped.
pub struct AnyonesPlace {
    _held: OwnedSemaphorePermit,
}

/// Checked for an email address nobody has, so that the answer takes as long as for a real one.
/// It asks for the same work as [`hash`], and no password is known to match it.
const NOBODYS: &str = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

impl Passwords {
    pub fn new() -> Self {
        Self {
            turn: Arc::new(Semaphore::new(1)),
            for_anyone: Arc::new(Semaphore::new(ANYONE_AT_ONCE)),
        }
    }

    /// A place for a check for anyone, such as signing in, if there is one free. Keep it until the check is done.
    pub fn place_for_anyone(&self) -> Option<AnyonesPlace> {
        let place = Arc::clone(&self.for_anyone).try_acquire_owned();
        place.ok().map(|held| AnyonesPlace { _held: held })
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
        let turn = Arc::clone(&self.turn).acquire_owned().await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_few_checks_for_anyone_wait_for_the_turn() {
        let passwords = Passwords::new();
        // A User's own work has the turn.
        let turn = Arc::clone(&passwords.turn).acquire_owned().await.unwrap();
        let mut places: Vec<_> = (0..ANYONE_AT_ONCE)
            .map(|_| passwords.place_for_anyone().expect("a free place"))
            .collect();
        assert!(passwords.place_for_anyone().is_none());

        // A User's own work is never turned away.
        let own = passwords.clone();
        let own = tokio::spawn(async move { own.is_right("guess".into(), None).await });
        places.pop();
        assert!(passwords.place_for_anyone().is_some());
        drop(turn);
        assert!(!own.await.unwrap());
    }
}
