//! Connection checks of the "Verbindungen" settings page: SMTP login, Ollama and Anthropic model lists.
//!
//! Every check runs only on the user's click, on a background thread ([`Check`]), within [`CHECK_TIMEOUT`].
//! Secrets (SMTP password, Anthropic key) come in as arguments and never end up in an error text.

use std::fmt;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use deepdive_core::config::{MailConfig, MailSecurity};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{SmtpConnection, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use serde::Deserialize;

#[cfg(test)]
pub(crate) mod test_servers;

type Notify = Arc<dyn Fn() + Send + Sync>;

/// Keychain account of the SMTP password.
pub const SMTP_ACCOUNT: &str = "smtp";
/// Keychain account of the Anthropic API key.
pub const ANTHROPIC_ACCOUNT: &str = "anthropic";
/// Overall time limit of one check.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
/// Where the Anthropic API lives (tests use a local server instead).
pub const ANTHROPIC_API: &str = "https://api.anthropic.com";
const ANTHROPIC_VERSION: &str = "2026-10-21";
/// Largest answer read from a server.
const MAX_BODY: u64 = 8 * 1024 * 1024;
/// A model list longer than this many pages is not believed.
const MAX_PAGES: usize = 100;

/// Why a check failed. The texts never contain a password or key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckError {
    /// No (complete) answer within the time limit.
    Timeout,
    /// The server could not be reached.
    Network(String),
    /// Login rejected: wrong user name, password or key.
    Auth,
    /// Logged in, but not allowed.
    Forbidden,
    /// The encryption could not be set up (certificate, no STARTTLS, ...).
    Tls(String),
    Other(String),
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckError::Timeout => f.write_str("no answer within the time limit"),
            CheckError::Network(e) => write!(f, "server not reachable: {e}"),
            CheckError::Auth => f.write_str("login rejected"),
            CheckError::Forbidden => f.write_str("access denied"),
            CheckError::Tls(e) => write!(f, "encryption failed: {e}"),
            CheckError::Other(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for CheckError {}

impl CheckError {
    /// The same error with every appearance of `secret` cut out of its text (a server may quote anything back).
    fn without(self, secret: &str) -> CheckError {
        if secret.is_empty() {
            return self;
        }
        let clean = |s: String| s.replace(secret, "***");
        match self {
            CheckError::Network(s) => CheckError::Network(clean(s)),
            CheckError::Tls(s) => CheckError::Tls(clean(s)),
            CheckError::Other(s) => CheckError::Other(clean(s)),
            e => e,
        }
    }
}

/// A model offered by a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub name: String,
}

fn http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        // a redirect could carry the key to another host: none are followed
        .max_redirects(0)
        .http_status_as_error(false)
        .build();
    ureq::Agent::new_with_config(config)
}

fn http_error(e: ureq::Error) -> CheckError {
    match e {
        ureq::Error::Timeout(_) => CheckError::Timeout,
        ureq::Error::Io(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
            CheckError::Timeout
        }
        ureq::Error::Io(_) | ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => {
            CheckError::Network(e.to_string())
        }
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) | ureq::Error::TlsRequired => CheckError::Tls(e.to_string()),
        ureq::Error::BadUri(_) | ureq::Error::Http(_) => CheckError::Other("invalid address".into()),
        e => CheckError::Other(e.to_string()),
    }
}

/// GET `url` with `query` and `headers`, all within `deadline`; the body of a 2xx answer.
fn http_get(
    url: &str,
    query: &[(&str, &str)],
    headers: &[(&str, &str)],
    deadline: Instant,
) -> Result<Vec<u8>, CheckError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(CheckError::Timeout);
    }
    let mut request = http_agent().get(url);
    for (k, v) in query {
        request = request.query(k, v);
    }
    for (k, v) in headers {
        request = request.header(*k, *v);
    }
    let mut response = request
        .config()
        .timeout_global(Some(remaining))
        .build()
        .call()
        .map_err(http_error)?;
    match response.status().as_u16() {
        200..=299 => response
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_vec()
            .map_err(http_error),
        401 => Err(CheckError::Auth),
        403 => Err(CheckError::Forbidden),
        code => Err(CheckError::Other(format!("the server answered HTTP {code}"))),
    }
}

fn parse<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, CheckError> {
    serde_json::from_slice(body).map_err(|_| CheckError::Other("unexpected answer from the server".into()))
}

/// The models of the Ollama server at `url` (`GET {url}/api/tags`).
pub fn ollama_models(url: &str, timeout: Duration) -> Result<Vec<Model>, CheckError> {
    #[derive(Deserialize)]
    struct Tags {
        models: Vec<Tag>,
    }
    #[derive(Deserialize)]
    struct Tag {
        name: String,
    }
    let deadline = Instant::now() + timeout;
    let url = format!("{}/api/tags", url.trim().trim_end_matches('/'));
    let tags: Tags = parse(&http_get(&url, &[], &[], deadline)?)?;
    Ok(tags
        .models
        .into_iter()
        .map(|t| Model {
            id: t.name.clone(),
            name: t.name,
        })
        .collect())
}

/// All models the Anthropic API at `base` offers to `key` (`GET {base}/v1/models`, every page).
pub fn anthropic_models(base: &str, key: &str, timeout: Duration) -> Result<Vec<Model>, CheckError> {
    #[derive(Deserialize)]
    struct Page {
        data: Vec<ApiModel>,
        #[serde(default)]
        has_more: bool,
        #[serde(default)]
        last_id: Option<String>,
    }
    #[derive(Deserialize)]
    struct ApiModel {
        id: String,
        #[serde(default)]
        display_name: Option<String>,
    }
    let deadline = Instant::now() + timeout;
    let url = format!("{}/v1/models", base.trim().trim_end_matches('/'));
    let headers = [("x-api-key", key), ("anthropic-version", ANTHROPIC_VERSION)];
    let mut models = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut query = vec![("limit", "1000")];
        if let Some(id) = &after {
            query.push(("after_id", id.as_str()));
        }
        let body = http_get(&url, &query, &headers, deadline).map_err(|e| e.without(key))?;
        let page: Page = parse(&body)?;
        models.extend(page.data.into_iter().map(|m| Model {
            name: m.display_name.filter(|n| !n.is_empty()).unwrap_or_else(|| m.id.clone()),
            id: m.id,
        }));
        match page.last_id {
            Some(last) if page.has_more && after.as_deref() != Some(last.as_str()) => after = Some(last),
            _ => return Ok(models),
        }
    }
    Err(CheckError::Other("the model list does not end".into()))
}

/// Logs in to the SMTP server of `cfg` with `password` and logs out again; no mail is sent.
/// [`MailSecurity::StartTls`] requires STARTTLS (no fallback to plain text), [`MailSecurity::Tls`] is implicit TLS.
pub fn smtp_check(cfg: &MailConfig, password: &str, timeout: Duration) -> Result<(), CheckError> {
    if cfg.host.trim().is_empty() {
        return Err(CheckError::Other("no server given".into()));
    }
    let (cfg, secret) = (cfg.clone(), password.to_string());
    let (tx, rx) = mpsc::channel();
    // The socket timeouts bound every single step (lettre sets them before the first read, which also drives the lazy
    // rustls handshake); the channel bounds the whole.
    std::thread::spawn(move || {
        let _ = tx.send(smtp_session(&cfg, &secret, timeout).map_err(|e| e.without(&secret)));
    });
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(CheckError::Timeout),
        Err(RecvTimeoutError::Disconnected) => Err(CheckError::Other("the check stopped unexpectedly".into())),
    }
}

fn smtp_error(e: lettre::transport::smtp::Error) -> CheckError {
    let timed_out = {
        let mut source = std::error::Error::source(&e);
        let mut found = false;
        while let Some(err) = source {
            if let Some(io) = err.downcast_ref::<std::io::Error>() {
                found = matches!(io.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock);
                break;
            }
            source = err.source();
        }
        found
    };
    if e.is_timeout() || timed_out {
        CheckError::Timeout
    } else if let Some(code) = e.status() {
        // only the code: the server's text may quote anything back
        match code.to_string().as_str() {
            // 535 login refused; 534 / 530: login not accepted (an app password or another method is required)
            "535" | "534" | "530" => CheckError::Auth,
            code => CheckError::Other(format!("the server answered {code}")),
        }
    } else if e.is_tls() {
        CheckError::Tls(e.to_string())
    } else if e.is_response() {
        // fixed texts: the message of these may carry server text (which may echo the AUTH data)
        CheckError::Other("the server's answer was not understood".into())
    } else if e.is_client() {
        CheckError::Other("no usable login method".into())
    } else {
        CheckError::Network(e.to_string())
    }
}

fn smtp_session(cfg: &MailConfig, password: &str, timeout: Duration) -> Result<(), CheckError> {
    let host = cfg.host.trim();
    let hello = ClientId::default();
    let tls = match cfg.security {
        MailSecurity::None => None,
        MailSecurity::StartTls | MailSecurity::Tls => {
            Some(TlsParameters::new_rustls(host.to_string()).map_err(|e| CheckError::Tls(e.to_string()))?)
        }
    };
    let implicit = tls.as_ref().filter(|_| cfg.security == MailSecurity::Tls);
    let mut conn =
        SmtpConnection::connect((host, cfg.port), Some(timeout), &hello, implicit, None).map_err(smtp_error)?;
    if cfg.security == MailSecurity::StartTls {
        if !conn.can_starttls() {
            conn.abort();
            return Err(CheckError::Tls("the server does not offer STARTTLS".into()));
        }
        if let Some(tls) = &tls {
            conn.starttls(tls, &hello).map_err(smtp_error)?;
        }
    }
    let credentials = Credentials::new(cfg.user.clone(), password.to_string());
    match conn.auth(&[Mechanism::Plain, Mechanism::Login], &credentials) {
        // only 235 means "authenticated"; any other positive answer is not a login
        Ok(reply) if reply.code().to_string() == "235" => {}
        Ok(_) => {
            conn.abort();
            return Err(CheckError::Auth);
        }
        Err(e) => {
            conn.abort();
            return Err(smtp_error(e));
        }
    }
    // logged in: that is the check; a failing goodbye does not change it
    let _ = conn.quit();
    Ok(())
}

/// One check running on a thread; the UI polls it every frame while [`Check::running`]. `E` is the error of the
/// job: [`CheckError`], or a wider one of the caller (e.g. reading the keychain inside the job).
pub struct Check<E = CheckError> {
    rx: Option<Receiver<Result<Vec<Model>, E>>>,
}

impl Check {
    /// Runs `job` on a new thread and calls `notify` (repaint) when it is done.
    pub fn start(job: impl FnOnce() -> Result<Vec<Model>, CheckError> + Send + 'static, notify: Notify) -> Check {
        Check::start_with(job, notify)
    }
}

impl<E: From<CheckError> + Send + 'static> Check<E> {
    /// [`Check::start`] for a job with its own error type.
    pub fn start_with(job: impl FnOnce() -> Result<Vec<Model>, E> + Send + 'static, notify: Notify) -> Check<E> {
        let (tx, rx) = mpsc::channel();
        /// Repaints when the thread ends, also by a panic (then `tx` is gone and `poll` reports it).
        struct NotifyOnDrop(Notify);
        impl Drop for NotifyOnDrop {
            fn drop(&mut self) {
                (self.0)();
            }
        }
        std::thread::spawn(move || {
            let _notify = NotifyOnDrop(notify);
            let _ = tx.send(job());
        });
        Check { rx: Some(rx) }
    }

    /// The result once the job is done (handed out once), `None` while it runs and afterwards.
    pub fn poll(&mut self) -> Option<Result<Vec<Model>, E>> {
        let result = match self.rx.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(CheckError::Other("the check stopped unexpectedly".into()).into()),
        };
        self.rx = None;
        Some(result)
    }

    pub fn running(&self) -> bool {
        self.rx.is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use deepdive_core::config::MailSecurity;

    use super::test_servers::{HttpServer, SmtpOptions, SmtpServer, silent_server};
    use super::*;

    const KEY: &str = "sk-ant-TEST-SECRET-KEY-0123";
    const PASSWORD: &str = "pw-SECRET-4711";
    const SHORT: Duration = Duration::from_secs(5);

    fn model(id: &str, name: &str) -> Model {
        Model {
            id: id.into(),
            name: name.into(),
        }
    }

    fn smtp_server(mechanisms: &str) -> SmtpServer {
        SmtpServer::start(SmtpOptions {
            user: "me@example.org".into(),
            password: PASSWORD.into(),
            mechanisms: mechanisms.into(),
            // a careless server quoting the password back
            reject_text: format!("bad credentials ({PASSWORD})"),
            accept_line: "235 2.7.0 Authentication successful".into(),
        })
    }

    fn mail(port: u16, security: MailSecurity) -> MailConfig {
        MailConfig {
            host: "127.0.0.1".into(),
            port,
            security,
            user: "me@example.org".into(),
            from_address: "me@example.org".into(),
            from_name: String::new(),
        }
    }

    fn assert_no_secret(e: &CheckError) {
        for text in [e.to_string(), format!("{e:?}")] {
            assert!(!text.contains(KEY) && !text.contains(PASSWORD), "secret in {text}");
        }
    }

    #[test]
    fn ollama_lists_models() {
        let server = HttpServer::start(|_| {
            (
                200,
                r#"{"models":[{"name":"llava:13b"},{"name":"llama3.2-vision"}]}"#.into(),
            )
        });
        let models = ollama_models(&format!("{}/", server.url), SHORT).unwrap();
        assert_eq!(
            models,
            vec![
                model("llava:13b", "llava:13b"),
                model("llama3.2-vision", "llama3.2-vision")
            ]
        );
        let seen = server.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].target, "/api/tags", "trailing slash stripped");
    }

    #[test]
    fn ollama_bad_json_is_other_error() {
        let server = HttpServer::start(|_| (200, "<html>not json</html>".into()));
        assert!(matches!(ollama_models(&server.url, SHORT), Err(CheckError::Other(_))));
        let server = HttpServer::start(|_| (500, "{}".into()));
        assert!(matches!(ollama_models(&server.url, SHORT), Err(CheckError::Other(_))));
    }

    #[test]
    fn anthropic_lists_all_pages() {
        let server = HttpServer::start(|seen| {
            if seen.target.contains("after_id=m2") {
                (
                    200,
                    r#"{"data":[{"id":"m3","display_name":"Model Three","type":"model"}],"has_more":false,"first_id":"m3","last_id":"m3"}"#.into(),
                )
            } else {
                (
                    200,
                    r#"{"data":[{"id":"m1","display_name":"Model One"},{"id":"m2","display_name":"Model Two"}],"has_more":true,"first_id":"m1","last_id":"m2"}"#.into(),
                )
            }
        });
        let models = anthropic_models(&server.url, KEY, SHORT).unwrap();
        assert_eq!(
            models,
            vec![
                model("m1", "Model One"),
                model("m2", "Model Two"),
                model("m3", "Model Three")
            ]
        );
        let seen = server.requests();
        assert_eq!(seen.len(), 2);
        for s in &seen {
            assert!(s.target.starts_with("/v1/models"), "{}", s.target);
            assert_eq!(s.header("x-api-key"), Some(KEY));
            assert_eq!(s.header("anthropic-version"), Some("2026-10-21"));
        }
        assert!(!seen[0].target.contains("after_id"));
        assert!(seen[1].target.contains("after_id=m2"), "{}", seen[1].target);
    }

    #[test]
    fn anthropic_401_is_auth() {
        let server = HttpServer::start(|_| {
            (
                401,
                format!(
                    r#"{{"type":"error","error":{{"type":"authentication_error","message":"invalid x-api-key {KEY}"}}}}"#
                ),
            )
        });
        assert_eq!(anthropic_models(&server.url, KEY, SHORT), Err(CheckError::Auth));
    }

    #[test]
    fn anthropic_403_is_forbidden() {
        let server = HttpServer::start(|_| (403, r#"{"type":"error","error":{"type":"permission_error"}}"#.into()));
        assert_eq!(anthropic_models(&server.url, KEY, SHORT), Err(CheckError::Forbidden));
    }

    #[test]
    fn http_check_times_out_on_silent_server() {
        let url = format!("http://127.0.0.1:{}", silent_server());
        let start = Instant::now();
        let other = {
            let url = url.clone();
            std::thread::spawn(move || anthropic_models(&url, KEY, CHECK_TIMEOUT))
        };
        assert_eq!(ollama_models(&url, CHECK_TIMEOUT), Err(CheckError::Timeout));
        assert_eq!(other.join().unwrap(), Err(CheckError::Timeout));
        assert!(start.elapsed() <= Duration::from_secs(11), "{:?}", start.elapsed());
    }

    #[test]
    fn smtp_accepts_good_login() {
        for mechanisms in ["PLAIN LOGIN", "LOGIN"] {
            let server = smtp_server(mechanisms);
            assert_eq!(
                smtp_check(&mail(server.port, MailSecurity::None), PASSWORD, SHORT),
                Ok(()),
                "{mechanisms}"
            );
            let commands = server.commands();
            assert!(commands.iter().any(|c| c.starts_with("AUTH")), "{commands:?}");
            assert_eq!(commands.last().map(String::as_str), Some("QUIT"), "{commands:?}");
        }
    }

    #[test]
    fn smtp_rejects_bad_login_as_auth() {
        for mechanisms in ["PLAIN LOGIN", "LOGIN"] {
            let server = smtp_server(mechanisms);
            let r = smtp_check(&mail(server.port, MailSecurity::None), "wrong", SHORT);
            assert_eq!(r, Err(CheckError::Auth), "{mechanisms}");
        }
    }

    #[test]
    fn smtp_needs_a_235_to_count_as_logged_in() {
        for mechanisms in ["PLAIN LOGIN", "LOGIN"] {
            let server = SmtpServer::start(SmtpOptions {
                user: "me@example.org".into(),
                password: PASSWORD.into(),
                mechanisms: mechanisms.into(),
                reject_text: String::new(),
                accept_line: "250 OK".into(),
            });
            let r = smtp_check(&mail(server.port, MailSecurity::None), PASSWORD, SHORT);
            assert_eq!(r, Err(CheckError::Auth), "{mechanisms}");
        }
    }

    #[test]
    fn without_scrubs_the_secret_from_every_text() {
        for e in [
            CheckError::Network("a pw-SECRET-4711 b".into()),
            CheckError::Tls("pw-SECRET-4711".into()),
            CheckError::Other("x pw-SECRET-4711 pw-SECRET-4711".into()),
        ] {
            let clean = e.without(PASSWORD);
            assert!(!format!("{clean:?}").contains(PASSWORD), "{clean:?}");
        }
        assert_eq!(
            CheckError::Other("x pw y".into()).without("pw"),
            CheckError::Other("x *** y".into())
        );
    }

    #[test]
    fn smtp_sends_no_mail() {
        let server = smtp_server("PLAIN LOGIN");
        smtp_check(&mail(server.port, MailSecurity::None), PASSWORD, SHORT).unwrap();
        let commands = server.commands();
        assert!(
            !commands
                .iter()
                .any(|c| ["MAIL", "RCPT", "DATA"].iter().any(|v| c.to_uppercase().starts_with(v))),
            "{commands:?}"
        );
    }

    #[test]
    fn smtp_starttls_is_required() {
        // the fake server offers no STARTTLS: the check must stop before the password goes out in the clear
        let server = smtp_server("PLAIN LOGIN");
        let r = smtp_check(&mail(server.port, MailSecurity::StartTls), PASSWORD, SHORT);
        assert!(matches!(r, Err(CheckError::Tls(_))), "{r:?}");
        assert!(!server.commands().iter().any(|c| c.starts_with("AUTH")));
    }

    #[test]
    fn smtp_check_times_out_on_silent_server() {
        let port = silent_server();
        let start = Instant::now();
        let r = smtp_check(&mail(port, MailSecurity::None), PASSWORD, CHECK_TIMEOUT);
        assert_eq!(r, Err(CheckError::Timeout));
        assert!(start.elapsed() <= Duration::from_secs(11), "{:?}", start.elapsed());
    }

    #[test]
    fn errors_never_contain_the_secret() {
        let mut errors = Vec::new();
        let server = HttpServer::start(|_| (401, format!(r#"{{"message":"bad key {KEY}"}}"#)));
        errors.push(anthropic_models(&server.url, KEY, SHORT).unwrap_err());
        let server = HttpServer::start(|_| (403, format!(r#"{{"message":"forbidden {KEY}"}}"#)));
        errors.push(anthropic_models(&server.url, KEY, SHORT).unwrap_err());
        let server = HttpServer::start(|_| (500, format!(r#"{{"message":"oops {KEY}"}}"#)));
        errors.push(anthropic_models(&server.url, KEY, SHORT).unwrap_err());
        let server = HttpServer::start(|_| (200, format!("not json {KEY}")));
        errors.push(anthropic_models(&server.url, KEY, SHORT).unwrap_err());
        // nothing listens there
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        errors.push(anthropic_models(&format!("http://127.0.0.1:{closed}"), KEY, SHORT).unwrap_err());
        errors.push(smtp_check(&mail(closed, MailSecurity::None), PASSWORD, SHORT).unwrap_err());
        let server = SmtpServer::start(SmtpOptions {
            user: "someone else".into(),
            password: "other".into(),
            mechanisms: "PLAIN".into(),
            reject_text: format!("rejected {PASSWORD}"),
            accept_line: "235 2.7.0 Authentication successful".into(),
        });
        errors.push(smtp_check(&mail(server.port, MailSecurity::None), PASSWORD, SHORT).unwrap_err());
        let server = smtp_server("CRAM-MD5");
        errors.push(smtp_check(&mail(server.port, MailSecurity::None), PASSWORD, SHORT).unwrap_err());
        assert_eq!(errors.len(), 8);
        for e in &errors {
            assert_no_secret(e);
        }
    }

    #[test]
    fn check_runs_the_job_on_a_thread_and_notifies() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let mut check = Check::start(
            || Ok(vec![model("a", "A")]),
            Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let start = Instant::now();
        let result = loop {
            if let Some(r) = check.poll() {
                break r;
            }
            assert!(start.elapsed() < SHORT, "check never finished");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(result, Ok(vec![model("a", "A")]));
        assert!(!check.running());
        assert_eq!(check.poll(), None, "the result is handed out once");
        // the repaint comes right after the result was sent
        let start = Instant::now();
        while calls.load(Ordering::SeqCst) == 0 && start.elapsed() < SHORT {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn check_reports_a_job_that_panics() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let mut check = Check::start(
            || panic!("boom"),
            Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let start = Instant::now();
        let result = loop {
            if let Some(r) = check.poll() {
                break r;
            }
            assert!(start.elapsed() < SHORT, "check never finished");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(matches!(result, Err(CheckError::Other(_))));
        assert!(!check.running());
        // the repaint may come just after the channel closed
        let start = Instant::now();
        while calls.load(Ordering::SeqCst) == 0 && start.elapsed() < SHORT {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "a panicking job still repaints");
    }
}
