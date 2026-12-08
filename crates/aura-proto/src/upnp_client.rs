//! HTTP transport and SOAP invocation over the control endpoint.
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::digest;
use crate::upnp::{self, SOAP_NS};
pub const AURA_REALM: &str = "HTTPS Access";
#[derive(Debug)]
pub enum AuraUpnpError {
    /// Socket read/write failed.
    Io(String),
    /// Non-success HTTP status.
    Http(u16),
    /// Missing or invalid Digest challenge.
    Auth(String),
    /// SOAP fault returned by box.
    Soap { code: i32, description: String },
    /// Malformed HTTP or SOAP response.
    Protocol(String),
}

impl std::fmt::Display for AuraUpnpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(f, "AURA UPnP I/O: {message}"),
            Self::Http(status) => write!(f, "AURA UPnP HTTP status {status}"),
            Self::Auth(message) => write!(f, "AURA UPnP authentication: {message}"),
            Self::Soap { code, description } => {
                write!(f, "AURA UPnP error {code}: {description}")
            }
            Self::Protocol(message) => write!(f, "AURA UPnP protocol: {message}"),
        }
    }
}

impl std::error::Error for AuraUpnpError {}

impl From<io::Error> for AuraUpnpError {
    fn from(value: io::Error) -> Self {
        Self::Io(value.to_string())
    }
}
pub struct AuraUpnpClient {
    address: SocketAddr,
    user: String,
    password: String,
    timeout: Duration,
    nonce_count: u32,
}

impl AuraUpnpClient {
    pub fn new(address: SocketAddr, user: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            address,
            user: user.into(),
            password: password.into(),
            timeout: Duration::from_secs(15),
            nonce_count: 0,
        }
    }

    pub fn with_port(
        address: SocketAddr,
        port: u16,
        user: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        let mut client = Self::new(address, user, password);
        client.address.set_port(port);
        client
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }
    pub fn call(
        &mut self,
        action: &str,
        argument: &str,
    ) -> Result<BTreeMap<String, String>, AuraUpnpError> {
        if !valid_action(action) {
            return Err(AuraUpnpError::Protocol(format!(
                "invalid action name {action:?}"
            )));
        }
        let body = upnp::soap_envelope(action, argument);
        let response = self.post(action, body.as_bytes(), None)?;
        if response.status == 401 {
            let challenge = response.header("www-authenticate").ok_or_else(|| {
                AuraUpnpError::Auth("401 response has no WWW-Authenticate header".to_string())
            })?;
            let authorization = self.authorization(challenge)?;
            let response = self.post(action, body.as_bytes(), Some(&authorization))?;
            if response.status == 401 {
                return Err(AuraUpnpError::Auth(
                    "box rejected Digest authorization".to_string(),
                ));
            }
            if response.status != 200 {
                return Err(http_or_soap_error(response.status, &response.body));
            }
            return self.parse_body(&response.body);
        }
        if response.status != 200 {
            return Err(http_or_soap_error(response.status, &response.body));
        }
        self.parse_body(&response.body)
    }

    pub fn get_version(&mut self) -> Result<BTreeMap<String, String>, AuraUpnpError> {
        self.call("GetVersion", "")
    }

    pub fn list_info(&mut self) -> Result<BTreeMap<String, String>, AuraUpnpError> {
        self.call("GetListInfo", "")
    }

    pub fn device_by_index(
        &mut self,
        index: usize,
    ) -> Result<BTreeMap<String, String>, AuraUpnpError> {
        self.call("GetDeviceByIndex", &format!("<NewIndex>{index}</NewIndex>"))
    }

    pub fn device_by_handle(
        &mut self,
        handle: u16,
    ) -> Result<BTreeMap<String, String>, AuraUpnpError> {
        self.call(
            "GetDeviceByHandle",
            &format!("<NewDeviceHandle>{handle}</NewDeviceHandle>"),
        )
    }
    pub fn connect_device(
        &mut self,
        handle: u16,
    ) -> Result<BTreeMap<String, String>, AuraUpnpError> {
        self.call(
            "ConnectDevice",
            &format!("<NewDeviceHandle>{handle}</NewDeviceHandle>"),
        )
    }

    fn parse_body(&self, body: &[u8]) -> Result<BTreeMap<String, String>, AuraUpnpError> {
        let text = String::from_utf8_lossy(body);
        if let Some((code, description)) = upnp::parse_soap_error(&text) {
            return Err(AuraUpnpError::Soap { code, description });
        }
        Ok(upnp::parse_soap_values(&text).into_iter().collect())
    }

    fn authorization(&mut self, challenge: &str) -> Result<String, AuraUpnpError> {
        let (realm, nonce, qop_header) = digest::parse_challenge(challenge).ok_or_else(|| {
            AuraUpnpError::Auth("Digest challenge lacks realm or nonce".to_string())
        })?;
        if realm != AURA_REALM {
            return Err(AuraUpnpError::Auth(format!(
                "unexpected Digest realm {realm:?}"
            )));
        }
        let qop = qop_header
            .split(',')
            .map(str::trim)
            .find(|value| *value == "auth")
            .ok_or_else(|| {
                AuraUpnpError::Auth("Digest challenge does not offer qop=auth".to_string())
            })?;
        self.nonce_count = self.nonce_count.wrapping_add(1).max(1);
        let nc = format!("{:08x}", self.nonce_count);
        let cnonce = make_cnonce();
        Ok(digest::digest_authz(
            &self.user,
            &realm,
            &nonce,
            crate::AURA_CONTROL_URI,
            qop,
            "POST",
            &cnonce,
            &nc,
            &self.password,
        ))
    }

    fn post(
        &mut self,
        action: &str,
        body: &[u8],
        authorization: Option<&str>,
    ) -> Result<HttpResponse, AuraUpnpError> {
        let mut stream = TcpStream::connect_timeout(&self.address, self.timeout)?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;
        let mut request = format!(
            "POST {} HTTP/1.1\r\n\
             Host: {}:{}\r\n\
             Content-Type: text/xml; charset=\"utf-8\"\r\n\
             SOAPAction: \"{}#{}\"\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\
             User-Agent: AVM UPnP/1.0 Client 1.0\r\n",
            crate::AURA_CONTROL_URI,
            self.address.ip(),
            self.address.port(),
            SOAP_NS,
            action,
            body.len()
        );
        if let Some(authorization) = authorization {
            request.push_str("Authorization: ");
            request.push_str(authorization);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes())?;
        stream.write_all(body)?;
        stream.flush()?;
        read_http_response(stream)
    }
}

struct HttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

fn valid_action(action: &str) -> bool {
    !action.is_empty()
        && action
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn http_or_soap_error(status: u16, body: &[u8]) -> AuraUpnpError {
    if let Some((code, description)) = upnp::parse_soap_error(&String::from_utf8_lossy(body)) {
        return AuraUpnpError::Soap { code, description };
    }
    AuraUpnpError::Http(status)
}

fn make_cnonce() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut seed = [0u8; 8];
    if let Ok(mut random) = std::fs::File::open("/dev/urandom") {
        if random.read_exact(&mut seed).is_err() {
            seed = [0; 8];
        }
    }
    let mixed = u64::from_le_bytes(seed)
        ^ time.rotate_left(17)
        ^ counter.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    format!("{mixed:016x}")
}

fn read_http_response(mut stream: TcpStream) -> Result<HttpResponse, AuraUpnpError> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = find_header_end(&bytes) {
            break position;
        }
        if bytes.len() > 64 * 1024 {
            return Err(AuraUpnpError::Protocol(
                "HTTP headers too large".to_string(),
            ));
        }
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            return Err(AuraUpnpError::Protocol(
                "connection closed before HTTP headers".to_string(),
            ));
        }
        bytes.extend_from_slice(&buffer[..read]);
    };

    let header_text = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
    let mut lines = header_text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| AuraUpnpError::Protocol("missing HTTP status line".to_string()))?;
    let status = parse_status(status_line)?;
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(AuraUpnpError::Protocol(format!(
                "malformed HTTP header {line:?}"
            )));
        };
        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
    }

    let mut body = bytes[header_end + 4..].to_vec();
    if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
    {
        body = read_chunked_body(stream, body)?;
    } else if let Some(length) = headers.get("content-length") {
        let length: usize = length
            .parse()
            .map_err(|_| AuraUpnpError::Protocol("invalid Content-Length header".to_string()))?;
        if body.len() < length {
            let mut remaining = length - body.len();
            while remaining > 0 {
                let chunk_size = remaining.min(buffer.len());
                let read = stream.read(&mut buffer[..chunk_size])?;
                if read == 0 {
                    return Err(AuraUpnpError::Protocol(
                        "connection closed in HTTP body".to_string(),
                    ));
                }
                body.extend_from_slice(&buffer[..read]);
                remaining -= read;
            }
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

    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

fn parse_status(line: &str) -> Result<u16, AuraUpnpError> {
    let fields: Vec<_> = line.split_whitespace().collect();
    if !matches!(fields.first().copied(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(AuraUpnpError::Protocol(format!(
            "invalid HTTP status line {line:?}"
        )));
    }
    fields
        .get(1)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| AuraUpnpError::Protocol("missing HTTP status code".to_string()))
}

fn read_chunked_body(mut stream: TcpStream, mut body: Vec<u8>) -> Result<Vec<u8>, AuraUpnpError> {
    let mut output = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let line_end = find_crlf(&body)
            .ok_or_else(|| AuraUpnpError::Protocol("truncated chunk-size line".to_string()))?;
        let size_text = String::from_utf8_lossy(&body[..line_end])
            .trim()
            .to_string();
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| AuraUpnpError::Protocol("invalid chunk size".to_string()))?;
        body.drain(..line_end + 2);
        if size == 0 {
            break;
        }
        while body.len() < size + 2 {
            let read = stream.read(&mut buffer)?;
            if read == 0 {
                return Err(AuraUpnpError::Protocol(
                    "connection closed in chunked body".to_string(),
                ));
            }
            body.extend_from_slice(&buffer[..read]);
        }
        output.extend_from_slice(&body[..size]);
        body.drain(..size + 2);
    }
    Ok(output)
}

fn find_crlf(bytes: &[u8]) -> Option<usize> {
    bytes.windows(2).position(|window| window == b"\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn read_http_request(stream: &mut TcpStream) -> (String, String) {
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 1024];
        let header_end = loop {
            if let Some(position) = find_header_end(&bytes) {
                break position;
            }
            let read = stream.read(&mut buffer).expect("request headers");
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
            let read = stream.read(&mut buffer).expect("request body");
            assert_ne!(read, 0);
            body.extend_from_slice(&buffer[..read]);
        }
        body.truncate(length);
        (headers, String::from_utf8_lossy(&body).into_owned())
    }

    #[test]
    fn connect_device_uses_decimal_handle_and_digest_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("first request");
            let (headers, body) = read_http_request(&mut stream);
            assert!(!headers.to_ascii_lowercase().contains("authorization:"));
            assert!(body.contains("<u:ConnectDevice"));
            stream
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\n\
                      WWW-Authenticate: Digest realm=\"HTTPS Access\", nonce=\"server-nonce\", qop=\"auth\", algorithm=MD5\r\n\
                      Content-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .expect("401");

            let (mut stream, _) = listener.accept().expect("second request");
            let (headers, body) = read_http_request(&mut stream);
            assert!(headers.contains("Authorization: Digest "));
            assert!(headers.contains("username=\"test-user\""));
            assert!(headers.contains("realm=\"HTTPS Access\""));
            assert!(headers.contains("nonce=\"server-nonce\""));
            assert!(headers.contains("uri=\"/upnp/control/aura\""));
            assert!(headers.contains("nc=00000001"));
            assert!(headers.contains("qop=\"auth\""));
            assert!(body.contains("<NewDeviceHandle>65535</NewDeviceHandle>"));
            assert!(!body.contains("0xffff"));
            let response = "\
<s:Envelope><s:Body><u:ConnectDeviceResponse>\
<NewStatus>1</NewStatus><NewClientIP>192.0.2.1</NewClientIP>\
</u:ConnectDeviceResponse></s:Body></s:Envelope>";
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    )
                    .as_bytes(),
                )
                .expect("200");
        });

        let mut client = AuraUpnpClient::new(address, "test-user", "test-password");
        let values = client.connect_device(65535).expect("connect");
        assert_eq!(values.get("NewStatus").map(String::as_str), Some("1"));
        server.join().expect("server");
    }

    #[test]
    fn soap_fault_on_http_500_preserves_business_code() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("request");
            let _ = read_http_request(&mut stream);
            let response = "<?xml version=\"1.0\"?><s:Envelope><s:Body><s:Fault>\
<detail><UPnPError><errorCode>714</errorCode><errorDescription>NoSuchEntry</errorDescription>\
</UPnPError></detail></s:Fault></s:Body></s:Envelope>";
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    )
                    .as_bytes(),
                )
                .expect("fault");
        });

        let mut client = AuraUpnpClient::new(address, "user", "password");
        let error = client.connect_device(65535).expect_err("fault");
        assert!(matches!(
            error,
            AuraUpnpError::Soap {
                code: 714,
                ref description
            } if description == "NoSuchEntry"
        ));
        server.join().expect("server");
    }

    #[test]
    fn soap_fault_after_digest_auth_preserves_business_code() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("first request");
            let _ = read_http_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\n\
                      WWW-Authenticate: Digest realm=\"HTTPS Access\", nonce=\"server-nonce\", qop=\"auth\", algorithm=MD5\r\n\
                      Content-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .expect("401");
            let (mut stream, _) = listener.accept().expect("second request");
            let _ = read_http_request(&mut stream);
            let response = "<s:Envelope><s:Body><s:Fault><detail><UPnPError>\
<errorCode>714</errorCode><errorDescription>NoSuchEntry</errorDescription>\
</UPnPError></detail></s:Fault></s:Body></s:Envelope>";
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    )
                    .as_bytes(),
                )
                .expect("fault");
        });

        let mut client = AuraUpnpClient::new(address, "user", "password");
        let error = client.connect_device(65535).expect_err("fault");
        assert!(matches!(error, AuraUpnpError::Soap { code: 714, .. }));
        server.join().expect("server");
    }

    #[test]
    fn soap_fault_is_typed_error() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("request");
            let _ = read_http_request(&mut stream);
            let response = "<s:Envelope><s:Body><s:Fault><errorCode>719</errorCode>\
<errorDescription>destination unavailable</errorDescription></s:Fault></s:Body></s:Envelope>";
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    )
                    .as_bytes(),
                )
                .expect("fault");
        });

        let mut client = AuraUpnpClient::new(address, "user", "password");
        let error = client.list_info().expect_err("fault");
        match error {
            AuraUpnpError::Soap { code, description } => {
                assert_eq!(code, 719);
                assert_eq!(description, "destination unavailable");
            }
            other => panic!("expected SOAP error, got {other:?}"),
        }
        server.join().expect("server");
    }

    #[test]
    fn unexpected_realm_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("request");
            let _ = read_http_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\n\
                      WWW-Authenticate: Digest realm=\"wrong\", nonce=\"server-nonce\", qop=\"auth\"\r\n\
                      Content-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .expect("401");
        });

        let mut client = AuraUpnpClient::new(address, "user", "password");
        assert!(matches!(client.list_info(), Err(AuraUpnpError::Auth(_))));
        server.join().expect("server");
    }

    #[test]
    fn action_names_cannot_inject_headers() {
        let mut client =
            AuraUpnpClient::new("127.0.0.1:1".parse().expect("addr"), "user", "password");
        assert!(matches!(
            client.call("GetVersion\r\nX-Test: yes", ""),
            Err(AuraUpnpError::Protocol(_))
        ));
    }

    #[test]
    fn chunked_response_is_decoded() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("request");
            let _ = read_http_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
                      4\r\ntest\r\n0\r\n\r\n",
                )
                .expect("chunked");
        });

        let mut stream = TcpStream::connect(address).expect("connect");
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n")
            .expect("request");
        let response = read_http_response(stream.try_clone().expect("clone")).expect("response");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"test");
        drop(stream);
        server.join().expect("server");
    }
}
