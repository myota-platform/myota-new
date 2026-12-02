//! Delivering a rendered message: SMTP, or a maildrop for an environment with no relay.
//!
//! ## Why a hand-written SMTP client
//!
//! The service needs five commands — `EHLO`, `STARTTLS`, `AUTH`, `MAIL`/`RCPT`, `DATA` —
//! and `lettre` resolves `icu` 2, which needs Rust 1.88 against this repository's 1.85.
//! The client below is those five commands over a `rustls` stream, with the conversation
//! tested against a socket that answers the way a server does.
//!
//! **Hand-written and untested against a server is how it fails.** The `STARTTLS` branch once
//! read the `220` for a command it never sent; every test used `maildrop` or `Tls::None`, so
//! nothing spoke to a relay that offers `STARTTLS`, and the first real send blocked until the
//! socket timed out. The tests below now drive a scripted server on a real socket and assert
//! that each command is sent before its reply is read — including `STARTTLS` itself.
//!
//! ## Two transports, and why the second exists
//!
//! The test environment sends through `mail.spainip.es:587` (mailcow, `STARTTLS`, one mailbox),
//! configured by the `myota-core-smtp` ConfigMap and the Secret of the same name. The **maildrop**
//! transport remains for an environment with no relay at all: it writes each rendered message to
//! a file and reports it delivered, refuses to run when `CORE_ENVIRONMENT=production`, and logs a
//! warning at startup — a transport that silently discards mail in production is a worse failure
//! than one that refuses to start.
//!
//! The relay's queue id is recorded on the notification, because it is what a bounce cites. It is
//! read from where relays put it (`250 2.0.0 Ok: queued as 4F2A1C`), not from the second token,
//! which is the enhanced status code — a `provider_id` of `2.0.0` cites nothing.
//!
//! ## Fail closed
//!
//! With no transport configured the worker does not start. The API stays up: a registration
//! still writes its account, token and queued notification, so the flow is not lost — it is
//! waiting for an operator to give the deployment a way to send.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;

use crate::config::Config;
use crate::email::Message;

/// How long a connection, a read, or a write may take. A relay that accepts a connection and
/// then says nothing must not hold a worker for the length of a TCP timeout.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a message did not go out.
///
/// The distinction matters to the caller: a transient failure is retried on the backoff, a
/// permanent one is not. A 4xx from a relay is "try later"; a 5xx is "this will never work".
#[derive(Debug, Clone, thiserror::Error)]
pub enum MailError {
    /// Worth retrying: a 4xx answer, a timeout, a connection refused.
    #[error("transient: {0}")]
    Transient(String),
    /// Not worth retrying: a 5xx answer, a malformed address.
    #[error("permanent: {0}")]
    Permanent(String),
}

impl MailError {
    /// Whether another attempt could succeed.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Transient(_))
    }
}

/// How this deployment sends mail.
#[derive(Debug, Clone)]
pub enum Transport {
    /// A relay.
    Smtp(SmtpSettings),
    /// A directory of rendered messages, for an environment with no relay.
    Maildrop(PathBuf),
}

/// The SMTP settings.
#[derive(Debug, Clone)]
pub struct SmtpSettings {
    /// Host name.
    pub host: String,
    /// Port.
    pub port: u16,
    /// `starttls`, `implicit` or `none`.
    pub tls: Tls,
    /// Username, when the relay authenticates.
    pub username: Option<String>,
    /// Password, when the relay authenticates.
    pub password: Option<String>,
    /// The envelope sender.
    pub from: String,
    /// The display name on `From:`.
    pub from_name: String,
}

/// How the connection is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tls {
    /// Connect in the clear, then `STARTTLS`.
    StartTls,
    /// TLS from the first byte (port 465).
    Implicit,
    /// No TLS. Only for a relay on a private network, and refused for a remote host unless
    /// the operator says so explicitly.
    None,
}

/// The mailer: one transport, one sender.
#[derive(Clone)]
pub struct Mailer {
    transport: Transport,
    from: String,
    from_name: String,
}

impl Mailer {
    /// Reads the transport from configuration.
    ///
    /// `None` when nothing is configured — the caller decides whether that is fatal (the
    /// worker says yes) or merely means "queue it and wait" (the API).
    pub fn from_config(config: &Config) -> Result<Option<Self>, String> {
        let Some(settings) = config.mail_transport.clone() else {
            return Ok(None);
        };
        let mailer = match settings {
            Transport::Smtp(smtp) => Self {
                from: smtp.from.clone(),
                from_name: smtp.from_name.clone(),
                transport: Transport::Smtp(smtp),
            },
            Transport::Maildrop(directory) => Self {
                from: config.mail_from.clone(),
                from_name: config.mail_from_name.clone(),
                transport: Transport::Maildrop(directory),
            },
        };
        Ok(Some(mailer))
    }

    /// The address mail is sent from.
    #[must_use]
    pub fn from_address(&self) -> &str {
        &self.from
    }

    /// Delivers one message, returning the provider's id for the ledger.
    ///
    /// Runs on a blocking thread: SMTP is a conversation of small reads and writes, and a
    /// slow relay must not occupy an async worker.
    pub async fn send(&self, to: &str, message: &Message) -> Result<String, MailError> {
        let mailer = self.clone();
        let to = to.to_string();
        let message = message.clone();
        tokio::task::spawn_blocking(move || mailer.send_blocking(&to, &message))
            .await
            .map_err(|error| MailError::Transient(format!("the sender task ended: {error}")))?
    }

    fn send_blocking(&self, to: &str, message: &Message) -> Result<String, MailError> {
        if !looks_like_an_address(to) {
            return Err(MailError::Permanent(format!("{to:?} is not an address")));
        }
        match &self.transport {
            Transport::Maildrop(directory) => {
                std::fs::create_dir_all(directory).map_err(|error| {
                    MailError::Transient(format!("creating {}: {error}", directory.display()))
                })?;
                // The file name is the recipient and a random suffix: an operator looks for
                // an address, and two messages to one address must not overwrite each
                // other.
                let id = uuid::Uuid::new_v4();
                let name = format!("{}-{}.eml", to.replace('@', "_at_"), id.simple());
                let path = directory.join(name);
                let document = format!(
                    "From: {} <{}>\nTo: {to}\nSubject: {}\n\
                     Content-Type: multipart/alternative; boundary=\"myota\"\n\n\
                     --myota\nContent-Type: text/plain; charset=utf-8\n\n{}\n\
                     --myota\nContent-Type: text/html; charset=utf-8\n\n{}\n--myota--\n",
                    self.from_name, self.from, message.subject, message.text, message.html
                );
                std::fs::write(&path, document).map_err(|error| {
                    MailError::Transient(format!("writing {}: {error}", path.display()))
                })?;
                tracing::warn!(
                    path = %path.display(),
                    "maildrop transport: a message was written to a file, not sent"
                );
                Ok(format!("maildrop:{id}"))
            }
            Transport::Smtp(smtp) => smtp.send(to, &self.from, &self.from_name, message),
        }
    }
}

impl SmtpSettings {
    fn send(
        &self,
        to: &str,
        from: &str,
        from_name: &str,
        message: &Message,
    ) -> Result<String, MailError> {
        let tcp = TcpStream::connect((self.host.as_str(), self.port)).map_err(|error| {
            MailError::Transient(format!(
                "connecting to {}:{}: {error}",
                self.host, self.port
            ))
        })?;
        tcp.set_read_timeout(Some(IO_TIMEOUT))
            .and_then(|()| tcp.set_write_timeout(Some(IO_TIMEOUT)))
            .map_err(|error| MailError::Transient(error.to_string()))?;

        let mut stream: Box<dyn Conversation> = match self.tls {
            Tls::Implicit => Box::new(TlsStream::new(tcp, &self.host)?),
            _ => Box::new(tcp),
        };

        expect(&mut stream, "220")?;
        let banner = command(&mut stream, &format!("EHLO {}", client_name()))?;
        if !banner.starts_with('2') {
            return Err(code_error(&banner));
        }

        if self.tls == Tls::StartTls {
            // The command itself. It was missing: the branch read the `220` reply to a
            // `STARTTLS` that was never sent, so against a real relay the client blocked on a
            // reply that would not arrive until the socket's read timeout fired —
            // "transient: reading a reply: Resource temporarily unavailable (os error 11)".
            // Every test used `maildrop` or `Tls::None`, so nothing spoke to a server that
            // offers STARTTLS; the first real send found it.
            let answer = command(&mut stream, "STARTTLS")?;
            if !answer.starts_with("220") {
                return Err(code_error(&answer));
            }
            let plain = stream
                .into_plain()
                .ok_or_else(|| MailError::Permanent("STARTTLS on a TLS stream".to_string()))?;
            stream = Box::new(TlsStream::new(plain, &self.host)?);
            let answer = command(&mut stream, &format!("EHLO {}", client_name()))?;
            if !answer.starts_with('2') {
                return Err(code_error(&answer));
            }
        }

        if let (Some(username), Some(password)) = (&self.username, &self.password) {
            let token = base64::engine::general_purpose::STANDARD
                .encode(format!("\0{username}\0{password}").as_bytes());
            let answer = command(&mut stream, &format!("AUTH PLAIN {token}"))?;
            if !answer.starts_with('2') {
                return Err(code_error(&answer));
            }
        }

        let answer = command(&mut stream, &format!("MAIL FROM:<{from}>"))?;
        if !answer.starts_with('2') {
            return Err(code_error(&answer));
        }
        let answer = command(&mut stream, &format!("RCPT TO:<{to}>"))?;
        if !answer.starts_with('2') {
            return Err(code_error(&answer));
        }
        let answer = command(&mut stream, "DATA")?;
        if !answer.starts_with('3') {
            return Err(code_error(&answer));
        }

        let body = envelope(from, from_name, to, message);
        stream
            .write_all(body.as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|error| MailError::Transient(error.to_string()))?;
        let answer = read_reply(&mut stream)?;
        if !answer.starts_with('2') {
            return Err(code_error(&answer));
        }
        // A relay's queue id, when it gives one, is what a bounce cites later. The second
        // token is the enhanced status code — `250 2.0.0 Ok: queued as 4F2A1C` would have been
        // recorded as `2.0.0`, which cites nothing — so the queue id is read where relays put
        // it and the whole reply is the fallback.
        let id = provider_id(&answer);
        let _ = command(&mut stream, "QUIT");
        Ok(id)
    }
}

/// The message as SMTP wants it: CRLF line endings and dot-stuffing.
fn envelope(from: &str, from_name: &str, to: &str, message: &Message) -> String {
    let boundary = "myota";
    let head = format!(
        "From: {from_name} <{from}>\r\n\
         To: <{to}>\r\n\
         Subject: {}\r\n\
         Date: {}\r\n\
         Message-ID: <{}@myota>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/alternative; boundary=\"{boundary}\"\r\n\r\n",
        message.subject,
        chrono::Utc::now().to_rfc2822(),
        uuid::Uuid::new_v4()
    );
    let text = dot_stuff(&message.text.replace('\n', "\r\n"));
    let html = dot_stuff(&message.html.replace('\n', "\r\n"));
    format!(
        "{head}--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{text}\r\n\
         --{boundary}\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}\r\n\
         --{boundary}--\r\n.\r\n"
    )
}

/// The queue id from a relay's acceptance reply, or the reply itself.
///
/// Postfix and mailcow both say `250 2.0.0 Ok: queued as <ID>`; some say
/// `250 <ID> Message accepted`. The id is what a bounce or a delivery report cites, and it is
/// recorded on the notification so an operator can find the message in the relay's log.
fn provider_id(reply: &str) -> String {
    let lowered = reply.to_ascii_lowercase();
    if let Some(position) = lowered.find("queued as ") {
        let rest = &reply[position + "queued as ".len()..];
        if let Some(id) = rest.split_whitespace().next() {
            return id.trim_matches(|c: char| c == '<' || c == '>').to_string();
        }
    }
    // `250 <id> …` — a bare queue id in the second position that is not a status code.
    let mut tokens = reply.split_whitespace();
    let code = tokens.next().unwrap_or_default();
    if let Some(candidate) = tokens.next() {
        let looks_like_status = candidate.len() == 5
            && candidate.chars().next().is_some_and(|c| c.is_ascii_digit())
            && candidate.matches('.').count() == 2;
        if !looks_like_status && candidate.chars().any(|c| c.is_ascii_alphanumeric()) {
            return candidate
                .trim_matches(|c: char| c == '<' || c == '>')
                .to_string();
        }
    }
    // No queue id: keep what the relay said rather than inventing a word for it. A reply of
    // `250 ok` is a relay whose log is the only place the message can be found, and an
    // operator looking at `provider_id` should see that it said `ok`.
    let said = reply[code.len().min(reply.len())..].trim();
    if said.is_empty() {
        "smtp".to_string()
    } else {
        said.to_string()
    }
}

/// A line that begins with a dot is escaped, because a lone dot ends the DATA section.
fn dot_stuff(body: &str) -> String {
    let mut out = String::with_capacity(body.len() + 8);
    for (index, line) in body.split("\r\n").enumerate() {
        if index > 0 {
            out.push_str("\r\n");
        }
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
    }
    out
}

fn client_name() -> String {
    let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".to_string());
    format!("myota-core/{host}")
}

/// A connection that can be read and written, with or without TLS.
trait Conversation: Read + Write {
    /// The plain socket underneath, when this is a plain stream.
    fn into_plain(self: Box<Self>) -> Option<TcpStream>;
}

impl Conversation for TcpStream {
    fn into_plain(self: Box<Self>) -> Option<TcpStream> {
        Some(*self)
    }
}

/// A TLS stream over an owned socket.
struct TlsStream {
    stream: rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
}

impl TlsStream {
    fn new(tcp: TcpStream, host: &str) -> Result<Self, MailError> {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|error| {
            MailError::Permanent(format!("{host:?} is not a server name: {error}"))
        })?;
        let connection = rustls::ClientConnection::new(std::sync::Arc::new(config), name)
            .map_err(|error| MailError::Permanent(format!("TLS: {error}")))?;
        Ok(Self {
            stream: rustls::StreamOwned::new(connection, tcp),
        })
    }
}

impl Read for TlsStream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.stream.read(buffer)
    }
}

impl Write for TlsStream {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.stream.write(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

impl Conversation for TlsStream {
    fn into_plain(self: Box<Self>) -> Option<TcpStream> {
        None
    }
}

/// Reads one reply, joining continuation lines (`250-…` … `250 …`).
fn read_reply(stream: &mut Box<dyn Conversation>) -> Result<String, MailError> {
    let mut reader = BufReader::new(stream.as_mut());
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| MailError::Transient(format!("reading a reply: {error}")))?;
        if read == 0 {
            return Err(MailError::Transient(
                "the server closed the connection".to_string(),
            ));
        }
        let trimmed = line.trim_end();
        // `250-text` continues; `250 text` ends.
        let continues = trimmed.len() > 3 && trimmed.as_bytes()[3] == b'-';
        if !continues {
            return Ok(trimmed.to_string());
        }
    }
}

/// Sends one line and reads the reply.
fn command(stream: &mut Box<dyn Conversation>, line: &str) -> Result<String, MailError> {
    stream
        .write_all(format!("{line}\r\n").as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|error| MailError::Transient(format!("sending {line:?}: {error}")))?;
    read_reply(stream)
}

/// Asserts the reply starts with `code`.
fn expect(stream: &mut Box<dyn Conversation>, code: &str) -> Result<(), MailError> {
    let reply = read_reply(stream)?;
    if reply.starts_with(code) {
        Ok(())
    } else {
        Err(code_error(&reply))
    }
}

/// A 4xx reply is worth retrying; a 5xx is not; a greeting failure is transient.
fn code_error(reply: &str) -> MailError {
    let code: u16 = reply
        .get(..3)
        .and_then(|text| text.parse().ok())
        .unwrap_or(0);
    if (400..500).contains(&code) {
        MailError::Transient(reply.to_string())
    } else if (500..600).contains(&code) {
        MailError::Permanent(reply.to_string())
    } else {
        MailError::Transient(reply.to_string())
    }
}

/// A deliberately loose check: the relay is the authority on addresses, and this only
/// catches the empty or obviously broken one before opening a connection.
fn looks_like_an_address(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty() && domain.contains('.') && !value.contains(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn message() -> Message {
        Message {
            subject: "Confirm your address".to_string(),
            text: "Hello Ada,\n\n.leading dot line\nDone.\n".to_string(),
            html: "<p>Hello</p>".to_string(),
        }
    }

    #[test]
    fn an_obvious_non_address_is_refused_before_connecting() {
        let mailer = Mailer {
            transport: Transport::Maildrop(std::env::temp_dir()),
            from: "no-reply@example.org".to_string(),
            from_name: "MyOTA".to_string(),
        };
        let error = mailer
            .send_blocking("not-an-address", &message())
            .expect_err("refused");
        assert!(matches!(error, MailError::Permanent(_)), "{error}");
        assert!(!error.is_transient());
    }

    #[test]
    fn the_body_is_dot_stuffed_and_uses_crlf() {
        let body = envelope("a@example.org", "MyOTA", "b@example.org", &message());
        assert!(body.contains("\r\n..leading dot line"), "{body}");
        assert!(
            !body.contains("\n\n.leading dot line"),
            "no bare LF before the dot"
        );
        assert!(body.ends_with("--\r\n.\r\n"), "{body}");
    }

    /// A scripted SMTP server on a real socket.
    ///
    /// The conversation was never tested against a socket, and that is how a `STARTTLS` branch
    /// that never sent `STARTTLS` survived: every test used `maildrop` or `Tls::None`. This
    /// speaks just enough of the protocol to hold the client to the request/response order,
    /// and returns the lines it received so a test can assert what was sent and when.
    fn scripted_server(
        script: Vec<&'static str>,
    ) -> (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let address = listener.local_addr().expect("the address");
        let received = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&received);
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            let (socket, _) = listener.accept().expect("a connection");
            let mut writer = socket.try_clone().expect("a clone");
            let mut reader = BufReader::new(socket);
            writer.write_all(script[0].as_bytes()).expect("greeting");
            writer.flush().expect("flush");

            // One reply per client line, except that `354` means "send the body, then I answer":
            // the acceptance comes *after* the body, which is the ordering the first version of
            // this helper got wrong — it waited for the next command while the client waited for
            // the acceptance, and both sat until the socket timed out.
            let mut next = 1;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || next >= script.len() {
                    break;
                }
                log.lock().expect("log").push(line.trim_end().to_string());
                let reply = script[next];
                next += 1;
                writer.write_all(reply.as_bytes()).expect("reply");
                writer.flush().expect("flush");

                if reply.starts_with("354") {
                    loop {
                        let mut body_line = String::new();
                        if reader.read_line(&mut body_line).unwrap_or(0) == 0 {
                            break;
                        }
                        log.lock()
                            .expect("log")
                            .push(body_line.trim_end().to_string());
                        if body_line == ".\r\n" {
                            break;
                        }
                    }
                    if next < script.len() {
                        writer
                            .write_all(script[next].as_bytes())
                            .expect("acceptance");
                        writer.flush().expect("flush");
                        next += 1;
                    }
                }
            }
        });
        (address, received)
    }

    fn smtp_mailer(address: std::net::SocketAddr, tls: Tls, credentials: bool) -> Mailer {
        let (host, port) = (address.ip().to_string(), address.port());
        Mailer {
            transport: Transport::Smtp(SmtpSettings {
                host,
                port,
                tls,
                username: credentials.then(|| "user@example.org".to_string()),
                password: credentials.then(|| "secret".to_string()),
                from: "no-reply@example.org".to_string(),
                from_name: "MyOTA".to_string(),
            }),
            from: "no-reply@example.org".to_string(),
            from_name: "MyOTA".to_string(),
        }
    }

    #[test]
    fn the_queue_id_is_read_from_each_shape_a_relay_uses() {
        // Postfix and mailcow.
        assert_eq!(provider_id("250 2.0.0 Ok: queued as 4F2A1C"), "4F2A1C");
        // Exchange-style: the id in the second position.
        assert_eq!(provider_id("250 <QUEUEID-2> Message accepted"), "QUEUEID-2");
        // No id at all: what the relay said, so the ledger is not inventing a word.
        assert_eq!(provider_id("250 ok"), "ok");
        // A bare code.
        assert_eq!(provider_id("250"), "smtp");
    }

    #[test]
    fn the_client_sends_starttls_before_it_expects_the_go_ahead() {
        // The bug: the branch read the `220` reply to a command it never issued, so against a
        // real relay the client blocked until the socket timed out. The server here refuses
        // STARTTLS with `454`, which the client must report — and the assertion that matters is
        // that the server *received* `STARTTLS` before anything else was expected.
        let (address, received) = scripted_server(vec![
            "220 fake ESMTP\r\n",
            "250-fake\r\n250-STARTTLS\r\n250 OK\r\n",
            "454 4.7.0 TLS not available\r\n",
        ]);
        let mailer = smtp_mailer(address, Tls::StartTls, false);
        let error = mailer
            .send_blocking("someone@example.net", &message())
            .expect_err("a relay that refuses STARTTLS is a failure");
        let sent = received.lock().expect("log").clone();
        assert!(
            sent.iter().any(|line| line.starts_with("STARTTLS")),
            "the client never sent STARTTLS; it said: {sent:?}"
        );
        assert!(
            sent[1].starts_with("STARTTLS"),
            "STARTTLS must follow EHLO: {sent:?}"
        );
        assert!(format!("{error}").contains("454"), "{error}");
    }

    #[test]
    fn a_plain_relay_receives_the_whole_conversation() {
        let (address, received) = scripted_server(vec![
            "220 fake ESMTP\r\n",
            "250 fake\r\n",
            "250 2.1.0 Ok\r\n",
            "250 2.1.5 Ok\r\n",
            "354 End data with <CR><LF>.<CR><LF>\r\n",
            "250 2.0.0 Ok: queued as 4F2A1C\r\n",
            "221 Bye\r\n",
        ]);
        let mailer = smtp_mailer(address, Tls::None, false);
        let id = mailer
            .send_blocking("someone@example.net", &message())
            .expect("a plain relay on loopback accepts the message");

        // The queue id, not the enhanced status code: `2.0.0` cites nothing in a bounce.
        assert_eq!(id, "4F2A1C");

        let sent = received.lock().expect("log").clone();
        // The commands, in order, each asked for before the server answers it.
        let commands: Vec<&str> = sent
            .iter()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|word| matches!(*word, "EHLO" | "MAIL" | "RCPT" | "DATA" | "QUIT"))
            .collect();
        assert_eq!(
            commands,
            ["EHLO", "MAIL", "RCPT", "DATA", "QUIT"],
            "the client must ask for each step before the server answers it: {sent:?}"
        );

        // The body, on the wire: headers, the dot-stuffed line, and the terminator last.
        assert!(
            sent.iter()
                .any(|line| line == "Subject: Confirm your address"),
            "{sent:?}"
        );
        assert!(
            sent.iter().any(|line| line.starts_with("..leading")),
            "a leading dot must be doubled on the wire: {sent:?}"
        );
        assert_eq!(
            sent[sent.len() - 2],
            ".",
            "the body ends with the lone dot: {sent:?}"
        );
    }

    #[test]
    fn a_maildrop_message_is_written_and_named_after_the_recipient() {
        let directory =
            std::env::temp_dir().join(format!("myota-maildrop-{}", uuid::Uuid::new_v4()));
        let mailer = Mailer {
            transport: Transport::Maildrop(directory.clone()),
            from: "no-reply@example.org".to_string(),
            from_name: "MyOTA".to_string(),
        };
        let id = mailer
            .send_blocking("ada@example.org", &message())
            .expect("writes");
        assert!(id.starts_with("maildrop:"), "{id}");

        let entries: Vec<_> = std::fs::read_dir(&directory)
            .expect("directory")
            .filter_map(Result::ok)
            .collect();
        assert_eq!(entries.len(), 1);
        let name = entries[0].file_name().to_string_lossy().to_string();
        assert!(name.starts_with("ada_at_example.org-"), "{name}");
        let body = std::fs::read_to_string(entries[0].path()).expect("readable");
        assert!(body.contains("Subject: Confirm your address"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_relay_speaking_the_protocol_accepts_a_message() {
        // A fake relay on loopback, in plaintext: this drives the real conversation —
        // EHLO, MAIL, RCPT, DATA, the terminator — which is the part a hand-written client
        // gets wrong.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();

        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            socket.write_all(b"220 fake ESMTP\r\n").expect("greeting");
            let mut reader = BufReader::new(socket.try_clone().expect("clone"));
            let mut seen: Vec<String> = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim_end().to_string();
                seen.push(trimmed.clone());
                let upper = trimmed.to_uppercase();
                if upper.starts_with("EHLO") {
                    socket
                        .write_all(b"250-fake\r\n250 AUTH PLAIN\r\n")
                        .expect("ehlo");
                } else if upper.starts_with("MAIL FROM") || upper.starts_with("RCPT TO") {
                    socket.write_all(b"250 ok\r\n").expect("ok");
                } else if upper.starts_with("AUTH") {
                    socket.write_all(b"235 authenticated\r\n").expect("auth");
                } else if upper.starts_with("DATA") {
                    socket.write_all(b"354 go ahead\r\n").expect("data");
                    // Read until the lone dot.
                    loop {
                        let mut body_line = String::new();
                        if reader.read_line(&mut body_line).unwrap_or(0) == 0 {
                            break;
                        }
                        seen.push(body_line.trim_end().to_string());
                        if body_line.trim_end() == "." {
                            break;
                        }
                    }
                    // The shape a real relay uses. The assertion below used to read `2.0.0`
                    // with the comment "the relay's queue id is what a bounce would cite" —
                    // it was citing the enhanced status code, and the test preserved it.
                    socket
                        .write_all(b"250 2.0.0 Ok: queued as QUEUEID-1\r\n")
                        .expect("queued");
                } else if upper.starts_with("QUIT") {
                    socket.write_all(b"221 bye\r\n").expect("bye");
                    break;
                } else {
                    socket.write_all(b"250 ok\r\n").expect("ok");
                }
            }
            seen
        });

        let settings = SmtpSettings {
            host: "127.0.0.1".to_string(),
            port,
            tls: Tls::None,
            username: Some("ada".to_string()),
            password: Some("secret".to_string()),
            from: "no-reply@example.org".to_string(),
            from_name: "MyOTA".to_string(),
        };
        let id = settings
            .send(
                "bob@example.org",
                "no-reply@example.org",
                "MyOTA",
                &message(),
            )
            .expect("delivered");
        // The relay's queue id is what a bounce would cite.
        assert_eq!(id, "QUEUEID-1");

        let seen = server.join().expect("server");
        let joined = seen.join("\n");
        assert!(
            joined.contains("MAIL FROM:<no-reply@example.org>"),
            "{joined}"
        );
        assert!(joined.contains("RCPT TO:<bob@example.org>"), "{joined}");
        assert!(joined.contains("AUTH PLAIN "), "{joined}");
        assert!(
            joined.contains("..leading dot line"),
            "dot-stuffed: {joined}"
        );
    }

    #[test]
    fn a_four_hundred_reply_is_transient_and_a_five_hundred_is_permanent() {
        assert!(code_error("451 try later").is_transient());
        assert!(!code_error("550 no such user").is_transient());
        assert!(code_error("garbage").is_transient());
    }
}
