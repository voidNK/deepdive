//! Small fake HTTP and SMTP servers on `127.0.0.1` for the connection-check tests (no outside network).

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

/// One HTTP request as the fake server saw it.
#[derive(Clone, Debug)]
pub struct Seen {
    /// Path with query, e.g. `/v1/models?limit=1000`.
    pub target: String,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
}

impl Seen {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

type Handler = dyn Fn(&Seen) -> (u16, String) + Send + Sync;

/// An HTTP/1.1 server answering every request with `handler`'s status and JSON body.
pub struct HttpServer {
    pub url: String,
    pub seen: Arc<Mutex<Vec<Seen>>>,
}

impl HttpServer {
    pub fn start(handler: impl Fn(&Seen) -> (u16, String) + Send + Sync + 'static) -> HttpServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Handler> = Arc::new(handler);
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (handler, log) = (handler.clone(), log.clone());
                std::thread::spawn(move || serve_http(stream, handler.as_ref(), &log));
            }
        });
        HttpServer { url, seen }
    }

    pub fn requests(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve_http(stream: TcpStream, handler: &Handler, log: &Mutex<Vec<Seen>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((n, v)) = h.split_once(':') {
            headers.push((n.trim().to_lowercase(), v.trim().to_string()));
        }
    }
    let seen = Seen { target, headers };
    let (status, body) = handler(&seen);
    log.lock().unwrap().push(seen);
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}

/// A server that accepts connections and never says a word. Returns its port.
pub fn silent_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            held.push(stream); // keep open, never answer
        }
    });
    port
}

/// A minimal SMTP server without TLS: EHLO, AUTH PLAIN/LOGIN, MAIL/RCPT (recorded), QUIT.
pub struct SmtpServer {
    pub port: u16,
    /// Every command line received (AUTH data lines included).
    pub commands: Arc<Mutex<Vec<String>>>,
}

#[derive(Clone)]
pub struct SmtpOptions {
    pub user: String,
    pub password: String,
    /// The mechanisms offered after `AUTH ` in the EHLO answer, e.g. `"PLAIN LOGIN"`.
    pub mechanisms: String,
    /// Text of the 535 answer (a server might quote anything back).
    pub reject_text: String,
    /// The reply to a correct login (`235 ...` normally).
    pub accept_line: String,
}

impl SmtpServer {
    pub fn start(opts: SmtpOptions) -> SmtpServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = commands.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (opts, log) = (opts.clone(), log.clone());
                std::thread::spawn(move || serve_smtp(stream, &opts, &log));
            }
        });
        SmtpServer { port, commands }
    }

    pub fn commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().clone()
    }
}

fn serve_smtp(stream: TcpStream, opts: &SmtpOptions, log: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut out = stream;
    let read = |reader: &mut BufReader<TcpStream>| -> Option<String> {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => {
                let line = line.trim_end().to_string();
                log.lock().unwrap().push(line.clone());
                Some(line)
            }
        }
    };
    let verdict = |user: &str, pass: &str| {
        if user == opts.user && pass == opts.password {
            format!("{}\r\n", opts.accept_line)
        } else {
            format!("535 5.7.8 {}\r\n", opts.reject_text)
        }
    };
    if out.write_all(b"220 fake ESMTP ready\r\n").is_err() {
        return;
    }
    while let Some(line) = read(&mut reader) {
        let upper = line.to_uppercase();
        let reply = if upper.starts_with("EHLO") || upper.starts_with("HELO") {
            format!(
                "250-fake greets you\r\n250-AUTH {}\r\n250 8BITMIME\r\n",
                opts.mechanisms
            )
        } else if upper.starts_with("AUTH PLAIN") {
            let data = match line.split_whitespace().nth(2) {
                Some(d) => d.to_string(),
                None => {
                    let _ = out.write_all(b"334 \r\n");
                    read(&mut reader).unwrap_or_default()
                }
            };
            let decoded = String::from_utf8(base64_decode(&data)).unwrap_or_default();
            let mut parts = decoded.split('\0').skip(1);
            let (user, pass) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            verdict(user, pass)
        } else if upper.starts_with("AUTH LOGIN") {
            let user = match line.split_whitespace().nth(2) {
                Some(d) => d.to_string(),
                None => {
                    let _ = out.write_all(b"334 VXNlcm5hbWU6\r\n");
                    read(&mut reader).unwrap_or_default()
                }
            };
            let _ = out.write_all(b"334 UGFzc3dvcmQ6\r\n");
            let pass = read(&mut reader).unwrap_or_default();
            let user = String::from_utf8(base64_decode(&user)).unwrap_or_default();
            let pass = String::from_utf8(base64_decode(&pass)).unwrap_or_default();
            verdict(&user, &pass)
        } else if upper.starts_with("QUIT") {
            let _ = out.write_all(b"221 2.0.0 Bye\r\n");
            return;
        } else if upper.starts_with("MAIL") || upper.starts_with("RCPT") || upper.starts_with("NOOP") {
            "250 OK\r\n".to_string()
        } else {
            "500 5.5.1 unknown command\r\n".to_string()
        };
        if out.write_all(reply.as_bytes()).is_err() {
            return;
        }
    }
}

fn base64_decode(s: &str) -> Vec<u8> {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut n = 0;
    let mut out = Vec::new();
    for c in s.bytes().take_while(|&c| c != b'=') {
        let Some(v) = ABC.iter().position(|&a| a == c) else {
            continue;
        };
        bits = (bits << 6) | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    out
}

#[test]
fn base64_decode_works() {
    assert_eq!(base64_decode("AHVzZXIAcGFzcw=="), b"\0user\0pass");
    assert_eq!(base64_decode("VXNlcm5hbWU6"), b"Username:");
}
