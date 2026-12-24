//! A mail server that keeps what it is sent. No test sends an email anywhere else.

use std::{
    collections::HashMap,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
    thread,
};

use mail_parser::{AddressList, MessageParser};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    runtime,
    sync::{mpsc, oneshot, watch},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivatePkcs8KeyDer},
};

use super::soon;

/// Who may sign in to the servers with TLS.
pub const USERNAME: &str = "warder";
pub const PASSWORD: &str = "open sesame 42";
/// Both, as a client says them with `AUTH PLAIN`.
pub const SIGNS_IN: &str = "AHdhcmRlcgBvcGVuIHNlc2FtZSA0Mg==";

/// How a server's connections are encrypted.
#[derive(Clone, Copy, PartialEq)]
pub enum Encryption {
    /// Not at all, and nobody signs in.
    None,
    /// Once the client asks for it. Until then, the server takes no email.
    StartTls,
    /// From the start.
    Tls,
}

/// An SMTP server on this computer, for one test.
pub struct MailServer {
    address: SocketAddr,
    encryption: Encryption,
    /// In PEM. Only who is told to trust it does.
    pub certificate: String,
    replies: Replies,
    hanging: watch::Sender<bool>,
    told: Told,
    recipients: Recipients,
    emails: mpsc::UnboundedReceiver<Email>,
    /// Dropping it stops the server.
    _stop: oneshot::Sender<()>,
}

/// What the server says to a command in place of the usual, or `None` if it says nothing at all.
type Replies = Arc<Mutex<HashMap<&'static str, Option<String>>>>;

/// The commands that the server was sent, without what follows them.
type Told = Arc<Mutex<Vec<String>>>;

/// What the server says when it is told a recipient, in place of the usual, or `None` if it says nothing. And the
/// recipients that it was told, in order.
#[derive(Clone, Default)]
struct Recipients {
    replies: Arc<Mutex<HashMap<String, Option<String>>>>,
    told: Arc<Mutex<Vec<String>>>,
}

/// An email that the server accepted.
#[derive(Debug)]
pub struct Email {
    /// What the client called itself.
    pub client: String,
    /// The sender and the recipient that the server was told.
    pub sender: String,
    pub recipient: String,
    /// What the email itself says, decoded.
    pub from: String,
    pub to: String,
    pub subject: String,
    pub date: String,
    pub id: String,
    pub text: String,
    pub raw: String,
}

impl MailServer {
    /// Starts a server without encryption.
    pub fn start() -> Self {
        Self::start_with(Encryption::None)
    }

    pub fn start_with(encryption: Encryption) -> Self {
        let made = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(made.signing_key.serialize_der());
        let tls = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![made.cert.der().clone()], key.into())
            .unwrap();
        let tls = TlsAcceptor::from(Arc::new(tls));
        Self::start_encrypted_by(encryption, tls, made.cert.pem())
    }

    /// The same, with `tls`, whose certificate is `certificate`, such as one from an [`Internet`](super::internet::Internet).
    pub fn start_encrypted_by(
        encryption: Encryption,
        tls: TlsAcceptor,
        certificate: String,
    ) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (replies, told) = (Replies::default(), Told::default());
        let hanging = watch::Sender::new(false);
        let recipients = Recipients::default();
        let (keep, emails) = mpsc::unbounded_channel();
        let connection = Connection {
            encryption,
            tls,
            replies: replies.clone(),
            hanging: hanging.clone(),
            told: told.clone(),
            recipients: recipients.clone(),
            keep,
        };
        let (stop, stopping) = oneshot::channel::<()>();
        let answer = async move {
            let listener = TcpListener::from_std(listener).unwrap();
            while let Ok((stream, _)) = listener.accept().await {
                // A client may leave at any time.
                tokio::spawn(connection.clone().answer(stream));
            }
        };
        // On a thread of its own, so that it answers while the test waits for a process to exit.
        thread::spawn(move || {
            let runtime = runtime::Builder::new_current_thread().enable_all().build();
            runtime.unwrap().block_on(async {
                tokio::select! {
                    () = answer => {}
                    _ = stopping => {}
                }
            });
        });
        Self {
            address,
            encryption,
            certificate,
            replies,
            hanging,
            told,
            recipients,
            emails,
            _stop: stop,
        }
    }

    /// Where it really listens.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The settings with which Warder sends through this server, by their names in the environment.
    pub fn settings(&self) -> Vec<(&'static str, String)> {
        let mut settings = vec![
            ("SMTP_ADDRESS", self.address.ip().to_string()),
            ("SMTP_PORT", self.address.port().to_string()),
            ("MAILER_FROM_ADDRESS", "warder@example.com".to_owned()),
        ];
        let security = match self.encryption {
            Encryption::None => "none",
            Encryption::StartTls => "starttls",
            Encryption::Tls => "tls",
        };
        settings.push(("SMTP_SECURITY", security.to_owned()));
        if self.encryption != Encryption::None {
            settings.push(("SMTP_USERNAME", USERNAME.to_owned()));
            settings.push(("SMTP_PASSWORD", PASSWORD.to_owned()));
        }
        settings
    }

    /// Waits for the next email, in the order in which they were accepted.
    pub async fn next(&mut self) -> Email {
        soon(self.emails.recv()).await.unwrap()
    }

    /// Whether every email that was accepted has been looked at.
    pub fn is_empty(&self) -> bool {
        self.emails.is_empty()
    }

    /// Whether a client ever sent `command`.
    pub fn was_told(&self, command: &str) -> bool {
        self.told.lock().unwrap().iter().any(|it| it == command)
    }

    /// From now on says `reply` to `command`, such as `RCPT`. `CONNECT` is a new connection, and `.` the
    /// end of an email.
    pub fn reply(&self, command: &'static str, reply: &str) {
        let mut replies = self.replies.lock().unwrap();
        replies.insert(command, Some(reply.to_owned()));
    }

    /// From now on says nothing to `command`, and leaves the client waiting.
    pub fn hang(&self, command: &'static str) {
        self.hanging.send_replace(false);
        self.replies.lock().unwrap().insert(command, None);
    }

    /// Waits until a client is left waiting at the command of the last [`hang`](Self::hang).
    pub async fn until_hanging(&self) {
        let mut hanging = self.hanging.subscribe();
        // Cannot fail: `self` holds the sender.
        let _ = soon(hanging.wait_for(|is| *is)).await;
    }

    /// Answers new commands as usual again. A command that is still on its way counts as new, and an email whose end
    /// is, is accepted even if its client has given up since. So wait for [`until_hanging`](Self::until_hanging) first
    /// if it is to be lost.
    pub fn recover(&self) {
        self.replies.lock().unwrap().clear();
        self.recipients.replies.lock().unwrap().clear();
    }

    /// From now on says `reply` when it is told the recipient `recipient`, or nothing at all if it is `None`.
    pub fn reply_to(&self, recipient: &str, reply: Option<&str>) {
        let mut replies = self.recipients.replies.lock().unwrap();
        replies.insert(recipient.to_owned(), reply.map(ToOwned::to_owned));
    }

    /// How often it was told the recipient `recipient`.
    pub fn told_recipient(&self, recipient: &str) -> usize {
        let told = self.recipients.told.lock().unwrap();
        told.iter().filter(|it| *it == recipient).count()
    }
}

impl Email {
    /// The link on a line of its own.
    #[track_caller]
    pub fn link(&self) -> String {
        let mut lines = self.text.lines().map(str::trim);
        let link = lines.find(|line| line.starts_with("http"));
        let link = link.unwrap_or_else(|| panic!("no link in {}", self.text));
        link.to_owned()
    }
}

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

#[derive(Clone)]
struct Connection {
    encryption: Encryption,
    tls: TlsAcceptor,
    replies: Replies,
    /// Whether a client was left waiting since the last [`MailServer::hang`].
    hanging: watch::Sender<bool>,
    told: Told,
    recipients: Recipients,
    keep: mpsc::UnboundedSender<Email>,
}

impl Connection {
    async fn answer(self, stream: TcpStream) -> io::Result<()> {
        let mut is_encrypted = self.encryption == Encryption::Tls;
        let stream: Box<dyn Stream> = if is_encrypted {
            Box::new(self.tls.accept(stream).await?)
        } else {
            Box::new(stream)
        };
        let mut stream = BufReader::new(stream);
        self.say(&mut stream, "CONNECT", "220 mail.example.com")
            .await?;

        let mut is_signed_in = self.encryption == Encryption::None;
        let (mut client, mut sender, mut recipient) = Default::default();
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            let line = line.trim_end();
            let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
            self.told.lock().unwrap().push(command.to_owned());
            match command {
                "EHLO" => {
                    client = rest.to_owned();
                    let offer = match (self.encryption, is_encrypted) {
                        (Encryption::None, _) => "8BITMIME",
                        (_, false) => "STARTTLS",
                        (_, true) => "AUTH PLAIN",
                    };
                    let reply = format!("250-mail.example.com\r\n250 {offer}");
                    self.say(&mut stream, "EHLO", &reply).await?;
                }
                "STARTTLS" if !is_encrypted => {
                    self.say(&mut stream, "STARTTLS", "220 Go ahead").await?;
                    let encrypted = self.tls.accept(stream.into_inner()).await?;
                    stream = BufReader::new(Box::new(encrypted));
                    is_encrypted = true;
                }
                "AUTH" => {
                    is_signed_in = is_encrypted && rest == format!("PLAIN {SIGNS_IN}");
                    let reply = if is_signed_in {
                        "235 Welcome"
                    } else {
                        "535 5.7.8 Wrong"
                    };
                    self.say(&mut stream, "AUTH", reply).await?;
                }
                "MAIL" if is_signed_in => {
                    sender = address(rest);
                    self.say(&mut stream, "MAIL", "250 Fine").await?;
                }
                "RCPT" if is_signed_in => {
                    recipient = address(rest);
                    self.recipients.told.lock().unwrap().push(recipient.clone());
                    let reply = self
                        .recipients
                        .replies
                        .lock()
                        .unwrap()
                        .get(&recipient)
                        .cloned();
                    match reply {
                        Some(Some(reply)) => {
                            stream.write_all(format!("{reply}\r\n").as_bytes()).await?;
                            stream.flush().await?;
                        }
                        // Until the client gives up.
                        Some(None) => {
                            while stream.read_line(&mut String::new()).await? > 0 {}
                            return Ok(());
                        }
                        None => self.say(&mut stream, "RCPT", "250 Fine").await?,
                    }
                }
                "DATA" if is_signed_in => {
                    self.say(&mut stream, "DATA", "354 Go ahead").await?;
                    let mut raw = String::new();
                    while !raw.ends_with("\r\n.\r\n") {
                        if stream.read_line(&mut raw).await? == 0 {
                            return Ok(());
                        }
                    }
                    let raw = raw
                        .strip_suffix(".\r\n")
                        .unwrap()
                        .replace("\r\n..", "\r\n.");
                    let is_kept = !self.replies.lock().unwrap().contains_key(".");
                    if is_kept {
                        let email = read(raw, &client, &sender, &recipient);
                        // The test may have ended.
                        let _ = self.keep.send(email);
                    }
                    self.say(&mut stream, ".", "250 Accepted").await?;
                }
                "QUIT" => return self.say(&mut stream, "QUIT", "221 Goodbye").await,
                _ => self.say(&mut stream, "", "503 5.5.1 Not now").await?,
            }
        }
    }

    async fn say(
        &self,
        stream: &mut BufReader<Box<dyn Stream>>,
        command: &'static str,
        usual: &str,
    ) -> io::Result<()> {
        let reply = self.replies.lock().unwrap().get(command).cloned();
        match reply {
            Some(None) => {
                self.hanging.send_replace(true);
                // Until the client gives up.
                while stream.read_line(&mut String::new()).await? > 0 {}
                Err(io::ErrorKind::ConnectionAborted.into())
            }
            Some(Some(other)) => stream.write_all(format!("{other}\r\n").as_bytes()).await,
            None => stream.write_all(format!("{usual}\r\n").as_bytes()).await,
        }?;
        stream.flush().await
    }
}

/// The address in `FROM:<warder@example.com> ...`.
fn address(text: &str) -> String {
    let (_, address) = text.split_once('<').unwrap();
    address.split_once('>').unwrap().0.to_owned()
}

fn read(raw: String, client: &str, sender: &str, recipient: &str) -> Email {
    let message = MessageParser::default().parse(&raw).unwrap();
    let only = |addresses: Option<AddressList<'_>>| {
        let addresses = addresses.unwrap();
        assert_eq!(addresses.mailboxes().count(), 1, "{raw}");
        let address = addresses.first().unwrap().address().unwrap();
        address.to_owned()
    };
    Email {
        client: client.to_owned(),
        sender: sender.to_owned(),
        recipient: recipient.to_owned(),
        from: only(message.from()),
        to: only(message.to()),
        subject: message.subject().unwrap().to_owned(),
        date: message.date().unwrap().to_rfc3339(),
        id: message.message_id().unwrap().to_owned(),
        text: message.body_text(0).unwrap().into_owned(),
        raw,
    }
}
