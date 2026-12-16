//! The WebSocket to the brain, and an in-memory pair for tests.
//!
//! The skeleton speaks plain `ws://` to a brain on this machine only
//! (127.0.0.1, ::1 or localhost). A remote brain over `wss://` is a later,
//! opt-in step.
//!
//! Every handshake carries `Authorization: Bearer <token>`. The brain makes a
//! random token when it starts and writes it to a file only this user can
//! read ([`token_path`]); `FREEFALL_BRAIN_TOKEN` overrides it. Any other
//! local program without the token is refused before a session exists. The
//! token is never printed, logged or put in an error.

use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use tungstenite::client::IntoClientRequest;
use tungstenite::http::{HeaderValue, StatusCode, header::AUTHORIZATION};
use tungstenite::{Message, WebSocket};

use crate::protocol::SESSION_PATH;

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Text(String),
    Binary(Vec<u8>),
    Closed,
}

pub trait Transport {
    fn send_text(&mut self, text: String) -> Result<(), String>;
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String>;
    /// None when nothing arrived within `timeout`.
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String>;
}

/// Parse `ws://HOST:PORT/v1/session` and refuse anything that is not loopback.
pub fn loopback_addr(url: &str) -> Result<SocketAddr, String> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or("only ws:// to a local brain is supported")?;
    let (authority, path) = rest
        .split_once('/')
        .map(|(a, p)| (a, format!("/{p}")))
        .unwrap_or((rest, String::new()));
    if path != SESSION_PATH {
        return Err(format!("brain URL must end in {SESSION_PATH}"));
    }
    if authority.contains('@') {
        return Err("no credentials in the brain URL".into());
    }
    let addrs: Vec<SocketAddr> = authority
        .to_socket_addrs()
        .map_err(|e| format!("bad brain address: {e}"))?
        .collect();
    let addr = addrs.first().copied().ok_or("bad brain address")?;
    if !addrs.iter().all(|a| a.ip().is_loopback()) {
        return Err("the brain must be on this machine (loopback)".into());
    }
    Ok(addr)
}

/// The token env var; set, it wins over the file.
pub const TOKEN_ENV: &str = "FREEFALL_BRAIN_TOKEN";

/// Where the brain on `port` writes its token, per OS. Same rule as
/// `freefall.server.auth.token_path` in the brain.
pub fn token_path(port: u16) -> Option<PathBuf> {
    token_path_from(port, &|k| std::env::var_os(k).map(PathBuf::from))
}

pub fn token_path_from(port: u16, env: &dyn Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let file = format!("brain-{port}.token");
    if cfg!(windows) {
        return env("LOCALAPPDATA").map(|d| d.join("Freefall").join(file));
    }
    let home = env("HOME");
    if cfg!(target_os = "macos") {
        return home.map(|h| h.join("Library/Application Support/Freefall").join(file));
    }
    if let Some(run) = env("XDG_RUNTIME_DIR").filter(|p| !p.as_os_str().is_empty()) {
        return Some(run.join("freefall").join(file));
    }
    home.map(|h| h.join(".local/state/freefall").join(file))
}

/// A token as sent: non-empty, no whitespace or control characters, at
/// least 32 characters (the brain refuses shorter ones too).
pub fn valid_token(t: &str) -> bool {
    t.len() >= 32 && t.len() <= 512 && t.bytes().all(|b| b.is_ascii_graphic())
}

/// The token for the brain on `port`: `FREEFALL_BRAIN_TOKEN`, else the file.
pub fn brain_token(port: u16) -> Result<String, String> {
    if let Ok(t) = std::env::var(TOKEN_ENV) {
        let t = t.trim().to_string();
        return if valid_token(&t) {
            Ok(t)
        } else {
            Err(format!("{TOKEN_ENV} is set but is not a valid brain token"))
        };
    }
    let path = token_path(port).ok_or("no per-user folder for the brain token")?;
    let t = std::fs::read_to_string(&path)
        .map_err(|_| format!("no brain token at {}: is the brain running on port {port}?", path.display()))?;
    let t = t.trim().to_string();
    if !valid_token(&t) {
        return Err(format!("the brain token at {} is not valid", path.display()));
    }
    Ok(t)
}

pub struct WsTransport {
    ws: WebSocket<TcpStream>,
}

impl WsTransport {
    /// Connect with the token from [`brain_token`] for the URL's port.
    pub fn connect(url: &str, timeout: Duration) -> Result<Self, String> {
        let addr = loopback_addr(url)?;
        let token = brain_token(addr.port())?;
        Self::connect_with_token(url, &token, timeout)
    }

    pub fn connect_with_token(url: &str, token: &str, timeout: Duration) -> Result<Self, String> {
        let addr = loopback_addr(url)?;
        if !valid_token(token) {
            return Err("not a valid brain token".into());
        }
        let mut req = url.into_client_request().map_err(|_| "bad brain URL")?;
        let bearer = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| "not a valid brain token")?;
        req.headers_mut().insert(AUTHORIZATION, bearer);
        let stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("cannot reach the brain: {e}"))?;
        stream.set_nodelay(true).ok();
        stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        let (ws, _resp) = tungstenite::client::client(req, stream).map_err(|e| handshake_error(&e))?;
        Ok(WsTransport { ws })
    }
}

/// A handshake failure in words, without echoing the request (or its token).
fn handshake_error<S: tungstenite::handshake::HandshakeRole>(e: &tungstenite::HandshakeError<S>) -> String {
    match e {
        tungstenite::HandshakeError::Failure(tungstenite::Error::Http(resp)) if resp.status() == StatusCode::UNAUTHORIZED => {
            "the brain refused this client's token: restart the brain, or check FREEFALL_BRAIN_TOKEN".into()
        }
        tungstenite::HandshakeError::Failure(tungstenite::Error::Http(resp)) => {
            format!("handshake failed: HTTP {}", resp.status().as_u16())
        }
        tungstenite::HandshakeError::Failure(tungstenite::Error::Io(e)) => format!("handshake failed: {}", e.kind()),
        tungstenite::HandshakeError::Failure(_) => "handshake failed".into(),
        tungstenite::HandshakeError::Interrupted(_) => "handshake timed out".into(),
    }
}

impl Transport for WsTransport {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        self.ws.send(Message::text(text)).map_err(|e| e.to_string())
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.ws.send(Message::binary(bytes)).map_err(|e| e.to_string())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        self.ws
            .get_mut()
            .set_read_timeout(Some(timeout.max(Duration::from_millis(1))))
            .map_err(|e| e.to_string())?;
        loop {
            return match self.ws.read() {
                Ok(Message::Text(t)) => Ok(Some(Incoming::Text(t.as_str().to_string()))),
                Ok(Message::Binary(b)) => Ok(Some(Incoming::Binary(b.to_vec()))),
                Ok(Message::Close(_)) => Ok(Some(Incoming::Closed)),
                Ok(_) => continue, // ping/pong: tungstenite answers on the next write
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    Ok(None)
                }
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    Ok(Some(Incoming::Closed))
                }
                Err(e) => Err(e.to_string()),
            };
        }
    }
}

/// One end of an in-memory connection.
pub struct MemTransport {
    tx: Sender<Incoming>,
    rx: Receiver<Incoming>,
}

/// (client end, brain end).
pub fn mem_pair() -> (MemTransport, MemTransport) {
    let (a_tx, a_rx) = channel();
    let (b_tx, b_rx) = channel();
    (MemTransport { tx: a_tx, rx: b_rx }, MemTransport { tx: b_tx, rx: a_rx })
}

impl Transport for MemTransport {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        self.tx.send(Incoming::Text(text)).map_err(|_| "peer gone".into())
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.tx.send(Incoming::Binary(bytes)).map_err(|_| "peer gone".into())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(m) => Ok(Some(m)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Ok(Some(Incoming::Closed)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_brains() {
        assert!(loopback_addr("ws://127.0.0.1:8765/v1/session").is_ok());
        assert!(loopback_addr("ws://[::1]:8765/v1/session").is_ok());
        assert!(loopback_addr("ws://10.0.0.2:8765/v1/session").is_err());
        assert!(loopback_addr("ws://8.8.8.8:80/v1/session").is_err());
        assert!(loopback_addr("wss://127.0.0.1:8765/v1/session").is_err());
        assert!(loopback_addr("ws://127.0.0.1:8765/other").is_err());
        let with_credentials = format!("ws://user{}127.0.0.1:8765/v1/session", '@');
        assert!(loopback_addr(&with_credentials).is_err());
    }

    #[test]
    fn the_token_lives_in_a_per_user_folder() {
        let env = |k: &str| match k {
            "LOCALAPPDATA" => Some(PathBuf::from(r"C:\Users\a\AppData\Local")),
            "HOME" => Some(PathBuf::from("/home/a")),
            _ => None,
        };
        let p = token_path_from(8765, &env).unwrap();
        assert!(p.ends_with("brain-8765.token"));
        if cfg!(windows) {
            assert!(p.starts_with(r"C:\Users\a\AppData\Local\Freefall"));
        }
        assert!(token_path_from(8765, &|_| None).is_none(), "no per-user folder: no token, not a shared one");
    }

    #[test]
    fn only_well_formed_tokens_are_sent() {
        assert!(valid_token(&"a".repeat(32)));
        assert!(!valid_token(&"a".repeat(31)), "too short");
        assert!(!valid_token(""));
        assert!(!valid_token(&format!("{} x", "a".repeat(32))), "no spaces");
        assert!(!valid_token(&format!("{}\r\nX-Evil: 1", "a".repeat(32))), "no header injection");
    }

    /// A one-shot WebSocket server on loopback that answers 401 unless the
    /// handshake carries `want`. Returns the port and what it saw.
    fn server(want: &'static str) -> (u16, std::thread::JoinHandle<Option<String>>) {
        use tungstenite::handshake::server::{ErrorResponse, Request, Response};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut seen = None;
            let check = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                let got = req.headers().get(AUTHORIZATION).and_then(|v| v.to_str().ok()).map(String::from);
                seen = got.clone();
                if got.as_deref() == Some(want) {
                    Ok(resp)
                } else {
                    let mut e = ErrorResponse::new(None);
                    *e.status_mut() = StatusCode::UNAUTHORIZED;
                    Err(e)
                }
            };
            let _ = tungstenite::accept_hdr(stream, check);
            seen
        });
        (port, h)
    }

    #[test]
    fn the_handshake_carries_the_token_and_a_refusal_never_echoes_it() {
        let good = "g".repeat(40);
        let (port, h) = server("Bearer gggggggggggggggggggggggggggggggggggggggg");
        let url = format!("ws://127.0.0.1:{port}/v1/session");
        assert!(WsTransport::connect_with_token(&url, &good, Duration::from_secs(5)).is_ok());
        assert_eq!(h.join().unwrap().as_deref(), Some("Bearer gggggggggggggggggggggggggggggggggggggggg"));

        let wrong = "w".repeat(40);
        let (port, h) = server("Bearer gggggggggggggggggggggggggggggggggggggggg");
        let url = format!("ws://127.0.0.1:{port}/v1/session");
        let err = WsTransport::connect_with_token(&url, &wrong, Duration::from_secs(5)).err().unwrap();
        assert!(err.contains("refused this client's token"), "{err}");
        assert!(!err.contains(&wrong), "the token is never in an error");
        h.join().unwrap();

        assert!(WsTransport::connect_with_token(&url, "short", Duration::from_secs(1)).is_err());
    }
}
