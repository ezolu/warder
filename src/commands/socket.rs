//! The Unix socket in the data directory, through which a command reaches the running server.
//!
//! Each connection carries one command and its answer, both as JSON. The side that has said everything
//! closes its half.

use std::{
    fs::{self, Permissions},
    io::{self, ErrorKind},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixSocket, UnixStream},
    sync::oneshot,
    task::{JoinHandle, JoinSet},
};

use super::{Command, Context, Error};
use crate::Clock;

/// The longest command, in bytes.
const LONGEST: u64 = 64 * 1024;

/// What to print, or why it was not done.
type Answer = Result<String, String>;

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("socket")
}

/// The running server's end.
pub struct Socket {
    path: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    answering: JoinHandle<()>,
}

impl Socket {
    /// Starts to take commands. The data directory must be open in this process: then a socket that is
    /// there already was left by a server that was killed.
    pub fn open(data_dir: &Path, context: Context, clock: Clock) -> io::Result<Self> {
        let path = path(data_dir);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let socket = UnixSocket::new_stream()?;
        socket.bind(&path)?;
        // Nobody can connect before it listens, so there is no moment when others could.
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        let listener = socket.listen(16)?;
        let (stop, stopping) = oneshot::channel();
        let answering = tokio::spawn(answer_until_stopped(listener, context, clock, stopping));
        Ok(Self {
            path,
            stop: Some(stop),
            answering,
        })
    }

    /// Takes no more commands, and returns once those under way are done.
    pub async fn finish(&mut self) {
        if let Some(stop) = self.stop.take() {
            // While the data directory is still open, so it is not the socket of the next server.
            let _ = fs::remove_file(&self.path);
            let _ = stop.send(());
        }
        let _ = (&mut self.answering).await;
    }

    /// Ends the commands under way.
    pub fn abort(&self) {
        self.answering.abort();
    }
}

async fn answer_until_stopped(
    listener: UnixListener,
    context: Context,
    clock: Clock,
    mut stopping: oneshot::Receiver<()>,
) {
    let mut under_way = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stopping => break,
            Some(_) = under_way.join_next() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    under_way.spawn(answer(stream, context.clone()));
                }
                Err(error) => {
                    // Such as too many open files, which would fail again at once.
                    tracing::error!(%error, "the local socket failed");
                    clock.sleep_until(clock.now() + Duration::from_secs(1)).await;
                }
            }
        }
    }
    drop(listener);
    while under_way.join_next().await.is_some() {}
}

async fn answer(mut stream: UnixStream, context: Context) {
    let mut sent = Vec::new();
    let read = (&mut stream).take(LONGEST).read_to_end(&mut sent).await;
    if read.is_err() || sent.is_empty() {
        return;
    }
    let answer: Answer = match serde_json::from_slice::<Command>(&sent) {
        Ok(command) => command.run(&context).await.map_err(|error| {
            tracing::warn!(%error, "a command was not done");
            error.to_string()
        }),
        Err(_) => Err(
            "the running server does not know this command. It may be another version of Warder"
                .to_owned(),
        ),
    };
    let answer = serde_json::to_vec(&answer).expect("text can be JSON");
    // The person may have given up waiting.
    let _ = stream.write_all(&answer).await;
}

/// Has the running server do `command`. Returns `None` if no server runs on `data_dir`.
pub async fn ask(data_dir: &Path, command: &Command) -> Result<Option<Answer>, Error> {
    let path = path(data_dir);
    let stream = match UnixStream::connect(&path).await {
        Ok(stream) => stream,
        Err(error) => match error.kind() {
            // The second is one that a server left when it was killed.
            ErrorKind::NotFound | ErrorKind::ConnectionRefused => return Ok(None),
            _ => {
                return Err(Error::Unreachable {
                    path: path.display().to_string(),
                    source: error,
                });
            }
        },
    };
    let answer = exchange(stream, command).await;
    let answer = answer.map_err(|_| Error::NoAnswer)?;
    Ok(Some(answer))
}

async fn exchange(mut stream: UnixStream, command: &Command) -> io::Result<Answer> {
    stream.write_all(&serde_json::to_vec(command)?).await?;
    stream.shutdown().await?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await?;
    Ok(serde_json::from_slice(&answer)?)
}
