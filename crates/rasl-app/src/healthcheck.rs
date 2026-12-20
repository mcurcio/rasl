//! The container's health check, `rasl-healthcheck`: exit 0 when the local server's
//! `GET /health` answers 200, else 1. A port of the Python image's `docker/healthcheck.py`, so
//! the Rust image needs no Python and no HTTP client.
//!
//! The port comes from `RASL_PORT` (default 8080), the variable the container's entrypoint
//! passes to `--api-port`. `/health` answers 503 when the graph has stopped ticking and 200
//! when it is ok or only degraded ([`crate::server::health`]).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

/// The environment variable naming the server's port.
pub const PORT_ENV: &str = "RASL_PORT";

/// The port without [`PORT_ENV`].
pub const DEFAULT_PORT: u16 = 8080;

/// How long connecting, sending and reading may each take (`healthcheck.py`'s timeout).
pub const TIMEOUT: Duration = Duration::from_secs(4);

/// Ask `http://127.0.0.1:<port>/health` for the server's health.
///
/// # Errors
/// Why the server is not healthy, naming the URL: it did not answer within [`TIMEOUT`], its
/// answer was not HTTP, or its status was not 200.
pub fn check(port: u16) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{port}/health");
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let status = (|| -> std::io::Result<String> {
        let mut stream = TcpStream::connect_timeout(&address, TIMEOUT)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        stream.write_all(
            format!("GET /health HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )?;
        let mut head = Vec::new();
        let mut byte = [0u8];
        while head.len() < 256 && !head.ends_with(b"\r\n") && stream.read(&mut byte)? == 1 {
            head.push(byte[0]);
        }
        Ok(String::from_utf8_lossy(&head).trim_end().to_string())
    })()
    .map_err(|e| format!("{url}: {e}"))?;
    match status.split(' ').nth(1) {
        Some("200") if status.starts_with("HTTP/") => Ok(()),
        Some(code) if status.starts_with("HTTP/") => Err(format!("{url} answered {code}")),
        _ => Err(format!("{url}: not an HTTP answer: {status:?}")),
    }
}

/// The port named by `from_env` (the value of [`PORT_ENV`]), or [`DEFAULT_PORT`] without it.
///
/// # Errors
/// When it is set but is not a port number.
pub fn port(from_env: Option<OsString>) -> Result<u16, String> {
    match from_env {
        None => Ok(DEFAULT_PORT),
        Some(value) => {
            let text = value.to_string_lossy();
            text.parse()
                .map_err(|_| format!("{PORT_ENV} must be a port number, got '{text}'"))
        }
    }
}

/// Run the health check with `port_env` (the value of [`PORT_ENV`]); returns the exit code
/// and prints why to stderr when it is 1.
pub fn main(port_env: Option<OsString>) -> i32 {
    match port(port_env).and_then(check) {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("rasl-healthcheck: {why}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_port_comes_from_rasl_port_else_8080() {
        assert_eq!(port(None), Ok(8080));
        assert_eq!(port(Some("18080".into())), Ok(18080));
        assert!(port(Some("".into())).unwrap_err().contains("RASL_PORT"));
        assert!(port(Some("http".into())).is_err());
    }

    /// A server on a free port that answers one connection with `answer`.
    fn answering(answer: &'static str) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut request = [0u8; 512];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        port
    }

    #[test]
    fn only_a_200_is_healthy() {
        assert_eq!(check(answering("HTTP/1.1 200 OK\r\n\r\n{}")), Ok(()));
        let stalled = check(answering("HTTP/1.1 503 Service Unavailable\r\n\r\n"));
        assert!(stalled.unwrap_err().ends_with("/health answered 503"));
        assert!(check(answering("hello\r\n")).is_err());
    }

    #[test]
    fn no_server_is_unhealthy() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        assert!(check(port)
            .unwrap_err()
            .starts_with(&format!("http://127.0.0.1:{port}/health: ")));
    }
}
