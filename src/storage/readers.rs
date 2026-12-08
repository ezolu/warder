use std::{
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{Arc, Mutex, PoisonError},
};

use rusqlite::Connection;
use tokio::{sync::Semaphore, task::spawn_blocking};

use super::Error;

/// How many reads of one database run at the same time. Each connection keeps up to 2 MB in memory.
const CONNECTIONS: usize = 4;

/// Read-only connections to one database, each used by one read at a time.
pub(super) struct Readers(Arc<Pool>);

struct Pool {
    idle: Mutex<Vec<Connection>>,
    /// One permit for each connection in `idle`. Closed when the readers are.
    available: Arc<Semaphore>,
}

impl Readers {
    pub fn open(connect: impl Fn() -> Result<Connection, Error>) -> Result<Self, Error> {
        let connections = (0..CONNECTIONS)
            .map(|_| connect())
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self(Arc::new(Pool {
            idle: Mutex::new(connections),
            available: Arc::new(Semaphore::new(CONNECTIONS)),
        })))
    }

    /// Runs `work` on a thread where it may block, once a connection is free. A panic in it goes
    /// to the caller.
    pub async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> T + Send + 'static,
    ) -> Result<T, Error> {
        let permit = Arc::clone(&self.0.available)
            .acquire_owned()
            .await
            .map_err(|_| Error::Closed)?;
        let pool = Arc::clone(&self.0);
        let reading = spawn_blocking(move || {
            let mut connection = pool.take().ok_or(Error::Closed)?;
            let result = catch_unwind(AssertUnwindSafe(|| work(&mut connection)));
            pool.give_back(connection);
            drop(permit);
            Ok(result)
        });
        match reading.await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(panic))) => resume_unwind(panic),
            Ok(Err(closed)) => Err(closed),
            // The runtime is shutting down.
            Err(_) => Err(Error::Closed),
        }
    }

    /// Closes the connections: idle ones now, and one in use when its read ends.
    pub fn close(&self) {
        self.0.available.close();
        self.0.idle().clear();
    }
}

impl Pool {
    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<Connection>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(&self) -> Option<Connection> {
        self.idle().pop()
    }

    fn give_back(&self, connection: Connection) {
        let mut idle = self.idle();
        if !self.available.is_closed() {
            idle.push(connection);
        }
    }
}
