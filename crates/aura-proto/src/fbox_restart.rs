//! HTTP client for the box control web API (device-service calls).
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

use pbkdf2::pbkdf2_hmac;
use sha2::Sha256;

use crate::md5;
pub const DEFAULT_DISABLE_WAIT: Duration = Duration::from_secs(20);
pub const DEFAULT_ENABLE_WAIT: Duration = Duration::from_secs(20);
#[derive(Debug)]
pub enum AuraRestartError {
    Io(String),
    Http(u16),
    InvalidCredentials,
    Auth(String),
    Protocol(String),
}

impl std::fmt::Display for AuraRestartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(f, "FBox web API I/O: {message}"),
            Self::Http(status) => write!(f, "FBox web API HTTP status {status}"),
            Self::InvalidCredentials => write!(f, "FRITZ!Box rejected user name or password"),
            Self::Auth(message) => write!(f, "FBox web authentication: {message}"),
            Self::Protocol(message) => write!(f, "FBox web API protocol: {message}"),
        }
    }
}

impl std::error::Error for AuraRestartError {}

impl From<io::Error> for AuraRestartError {
    fn from(value: io::Error) -> Self {
        Self::Io(value.to_string())
    }
}
pub struct AuraRestartClient {
    address: SocketAddr,
    user: String,
    password: String,
    timeout: Duration,
}

impl AuraRestartClient {
    pub fn new(address: SocketAddr, user: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            address: SocketAddr::new(address.ip(), 80),
            user: user.into(),
            password: password.into(),
            timeout: Duration::from_secs(15),
        }
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// Build client with explicit web API port. Intended for tests and local
    /// mock servers; production uses TCP 80.
    pub fn with_port(
        address: SocketAddr,
        port: u16,
        user: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            address: SocketAddr::new(address.ip(), port),
            user: user.into(),
            password: password.into(),
            timeout: Duration::from_secs(15),
        }
    }
    pub fn verify_credentials(&self) -> Result<(), AuraRestartError> {
        self.login().map(|_| ())
    }
    pub fn get_aura_state(&self) -> Result<String, AuraRestartError> {
        let sid = self.login()?;
        let response = self.request("GET", "/api/v0/generic/aura", None, Some(sid.as_str()))?;
        Ok(String::from_utf8_lossy(&response.body).into_owned())
    }
    pub fn restart(&self) -> Result<(), AuraRestartError> {
        self.restart_with(DEFAULT_DISABLE_WAIT, DEFAULT_ENABLE_WAIT)
    }
    pub fn restart_with(
        &self,
        disable_wait: Duration,
        enable_wait: Duration,
    ) -> Result<(), AuraRestartError> {
        let sid = self.login()?;
        self.set_aura_enabled(&sid, false)?;
        std::thread::sleep(disable_wait);
        self.set_aura_enabled(&sid, true)?;
        std::thread::sleep(enable_wait);
        Ok(())
    }

    fn login(&self) -> Result<String, AuraRestartError> {
        let response = self.request("GET", "/login_sid.lua?version=2", None, None)?;
        let body = String::from_utf8_lossy(&response.body);
        let challenge = xml_tag(&body, "Challenge").ok_or_else(|| {
            AuraRestartError::Protocol("login response has no challenge".to_string())
        })?;
        let block_time = xml_tag(&body, "BlockTime")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        if block_time > 0 {
            std::thread::sleep(Duration::from_secs(block_time));
        }
        let challenge_response = solve_challenge(&challenge, &self.password)?;
        let form = format!(
            "username={}&response={}",
            percent_encode(&self.user),
            percent_encode(&challenge_response)
        );
        let response = self.request(
            "POST",
            "/login_sid.lua?version=2",
            Some(("application/x-www-form-urlencoded", form.into_bytes())),
            None,
        )?;
        let body = String::from_utf8_lossy(&response.body);
        let sid = xml_tag(&body, "SID")
            .ok_or_else(|| AuraRestartError::Protocol("login response has no SID".to_string()))?;
        if sid.is_empty() || sid.chars().all(|character| character == '0') {
            return Err(AuraRestartError::InvalidCredentials);
        }
        Ok(sid)
    }

    fn set_aura_enabled(&self, sid: &str, enabled: bool) -> Result<(), AuraRestartError> {
        let state = if enabled { "1" } else { "0" };
        let body = format!("{{\"enabled\":\"{state}\"}}").into_bytes();
        self.request(
            "PUT",
            "/api/v0/generic/aura",
            Some(("application/json", body)),
            Some(sid),
        )?;
        Ok(())
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, Vec<u8>)>,
        sid: Option<&str>,
    ) -> Result<HttpResponse, AuraRestartError> {
        let mut stream = TcpStream::connect_timeout(&self.address, self.timeout)?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;
        let body = body.map(|(_, body)| body).unwrap_or_default();
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: AVM UPnP/1.0 Client 1.0\r\nConnection: close\r\n",
            self.address.ip()
        );
        if let Some(sid) = sid {
            request.push_str("AUTHORIZATION: AVM-SID ");
            request.push_str(sid);
            request.push_str("\r\n");
        }
        if let Some(content_type) = body_request_type(method, path, body.as_slice()) {
            request.push_str("Content-Type: ");
            request.push_str(content_type);
            request.push_str("\r\n");
        }
        request.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        stream.write_all(request.as_bytes())?;
        stream.write_all(&body)?;
        stream.flush()?;
        let response = read_http_response(stream)?;
        if response.status != 200 {
            return Err(AuraRestartError::Http(response.status));
        }
        Ok(response)
    }
}

// Content type is selected by caller, but request helper currently receives
// borrowed body only. This helper keeps request construction local and avoids
// carrying secret values in formatted logs.
fn body_request_type(method: &str, path: &str, body: &[u8]) -> Option<&'static str> {
    if body.is_empty() {
        return None;
    }
    if method == "PUT" && path.contains("/generic/") {
        Some("application/json")
    } else if method == "POST" && path.contains("login_sid") {
        Some("application/x-www-form-urlencoded")
    } else {
        None
    }
}

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

fn read_http_response(mut stream: TcpStream) -> Result<HttpResponse, AuraRestartError> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        if bytes.len() > 64 * 1024 {
            return Err(AuraRestartError::Protocol(
                "HTTP headers too large".to_string(),
            ));
        }
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            return Err(AuraRestartError::Protocol(
                "connection closed before HTTP headers".to_string(),
            ));
        }
        bytes.extend_from_slice(&buffer[..read]);
    };
    let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
    let status_line = headers.lines().next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| AuraRestartError::Protocol("missing HTTP status".to_string()))?;
    let mut body = bytes[header_end + 4..].to_vec();
    if let Some(length) = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())
            .flatten()
    }) {
        while body.len() < length {
            let read = stream.read(&mut buffer)?;
            if read == 0 {
                return Err(AuraRestartError::Protocol(
                    "connection closed in HTTP body".to_string(),
                ));
            }
            body.extend_from_slice(&buffer[..read]);
        }
        body.truncate(length);
    } else {
        loop {
            let read = stream.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read]);
        }
    }
    Ok(HttpResponse { status, body })
}

fn xml_tag(xml: &str, name: &str) -> Option<String> {
    let opening = format!("<{name}>");
    let closing = format!("</{name}>");
    let start = xml.find(&opening)? + opening.len();
    let end = xml[start..].find(&closing)? + start;
    Some(xml[start..end].trim().to_string())
}

fn solve_challenge(challenge: &str, password: &str) -> Result<String, AuraRestartError> {
    if let Some(rest) = challenge.strip_prefix("2$") {
        let parts: Vec<&str> = rest.split('$').collect();
        if parts.len() != 4 {
            return Err(AuraRestartError::Auth(
                "invalid modern login challenge".to_string(),
            ));
        }
        let iterations_1: u32 = parts[0]
            .parse()
            .map_err(|_| AuraRestartError::Auth("invalid challenge iteration count".to_string()))?;
        let salt_1 = hex_decode(parts[1])
            .ok_or_else(|| AuraRestartError::Auth("invalid challenge salt".to_string()))?;
        let iterations_2: u32 = parts[2]
            .parse()
            .map_err(|_| AuraRestartError::Auth("invalid challenge iteration count".to_string()))?;
        let salt_2 = hex_decode(parts[3])
            .ok_or_else(|| AuraRestartError::Auth("invalid challenge salt".to_string()))?;
        let mut first = [0u8; 32];
        pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt_1, iterations_1, &mut first);
        let mut second = [0u8; 32];
        pbkdf2_hmac::<Sha256>(&first, &salt_2, iterations_2, &mut second);
        return Ok(format!("{}${}", parts[3], hex_encode(&second)));
    }

    let mut bytes = Vec::new();
    for unit in format!("{challenge}-{password}").encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    Ok(format!("{challenge}-{}", md5::md5(&bytes)))
}

fn hex_decode(value: &str) -> Option<Vec<u8>> {
    if value.len() % 2 != 0 {
        return None;
    }
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).ok())
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn percent_encode(value: &str) -> String {
    let mut output = String::new();
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                output.push(*byte as char);
            }
            _ => output.push_str(&format!("%{byte:02X}")),
        }
    }
    output
}

/// Build restart client for box IP.
pub fn client_for_ip(
    ip: IpAddr,
    user: impl Into<String>,
    password: impl Into<String>,
) -> AuraRestartClient {
    AuraRestartClient::new(SocketAddr::new(ip, 80), user, password)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn read_request(stream: &mut TcpStream) -> (String, String) {
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 1024];
        let header_end = loop {
            if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                break position;
            }
            let read = stream.read(&mut buffer).expect("headers");
            assert_ne!(read, 0);
            bytes.extend_from_slice(&buffer[..read]);
        };
        let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
        let mut body = bytes[header_end + 4..].to_vec();
        let length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().expect("length"))
            })
            .unwrap_or(0);
        while body.len() < length {
            let read = stream.read(&mut buffer).expect("body");
            assert_ne!(read, 0);
            body.extend_from_slice(&buffer[..read]);
        }
        body.truncate(length);
        (headers, String::from_utf8_lossy(&body).into_owned())
    }

    fn respond(stream: &mut TcpStream, status: &str, body: &str) {
        stream
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .expect("response");
    }

    fn serve_login(sid: &'static str) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("challenge");
            let (headers, _) = read_request(&mut stream);
            assert!(headers.starts_with("GET /login_sid.lua?version=2 "));
            respond(
                &mut stream,
                "200 OK",
                "<SessionInfo><Challenge>2$10$73616c74$10$73616c7432</Challenge><BlockTime>0</BlockTime></SessionInfo>",
            );

            let (mut stream, _) = listener.accept().expect("login");
            let (headers, body) = read_request(&mut stream);
            assert!(headers.starts_with("POST /login_sid.lua?version=2 "));
            assert!(body.contains("username=test-user"));
            let body = format!("<SessionInfo><SID>{sid}</SID></SessionInfo>");
            respond(&mut stream, "200 OK", &body);
        });
        (address, server)
    }

    #[test]
    fn credential_verification_accepts_valid_sid() {
        let (address, server) = serve_login("0123456789abcdef");
        AuraRestartClient::with_port(address, address.port(), "test-user", "test-password")
            .verify_credentials()
            .expect("valid credentials");
        server.join().expect("server");
    }

    #[test]
    fn credential_verification_rejects_zero_sid() {
        let (address, server) = serve_login("0000000000000000");
        let error =
            AuraRestartClient::with_port(address, address.port(), "test-user", "wrong-password")
                .verify_credentials()
                .expect_err("invalid credentials");
        assert!(matches!(error, AuraRestartError::InvalidCredentials));
        server.join().expect("server");
    }

    #[test]
    fn restart_logs_in_and_toggles_aura_off_then_on() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("challenge");
            let (headers, _) = read_request(&mut stream);
            assert!(headers.starts_with("GET /login_sid.lua?version=2 "));
            respond(
                &mut stream,
                "200 OK",
                "<SessionInfo><Challenge>2$10$73616c74$10$73616c7432</Challenge><BlockTime>0</BlockTime></SessionInfo>",
            );

            let (mut stream, _) = listener.accept().expect("login");
            let (headers, body) = read_request(&mut stream);
            assert!(headers.starts_with("POST /login_sid.lua?version=2 "));
            assert!(body.contains("username=test-user"));
            assert!(body.contains("response=73616c7432%24"));
            respond(
                &mut stream,
                "200 OK",
                "<SessionInfo><SID>0123456789abcdef</SID></SessionInfo>",
            );

            let (mut stream, _) = listener.accept().expect("disable");
            let (headers, body) = read_request(&mut stream);
            assert!(headers.starts_with("PUT /api/v0/generic/aura "));
            assert!(headers.contains("AUTHORIZATION: AVM-SID 0123456789abcdef"));
            assert_eq!(body, "{\"enabled\":\"0\"}");
            respond(&mut stream, "200 OK", "{}");

            let (mut stream, _) = listener.accept().expect("enable");
            let (_, body) = read_request(&mut stream);
            assert_eq!(body, "{\"enabled\":\"1\"}");
            respond(&mut stream, "200 OK", "{}");
        });

        let client =
            AuraRestartClient::with_port(address, address.port(), "test-user", "test-password");
        client
            .restart_with(Duration::ZERO, Duration::ZERO)
            .expect("restart");
        server.join().expect("server");
    }

    #[test]
    fn legacy_challenge_uses_utf16le_md5() {
        let response = solve_challenge("1234567z", "secret").expect("response");
        assert_eq!(response, "1234567z-14f28e1dc1a19fdb96ca61298745023b");
    }

    #[test]
    fn modern_challenge_chains_pbkdf2() {
        let response = solve_challenge("2$10$73616c74$10$73616c7432", "secret").expect("response");
        assert_eq!(
            response,
            "73616c7432$74bc8b03c4145065cc23ed4ae84e4a3203e5e21107aa8156c2fc4c52f26d0791"
        );
    }
}
