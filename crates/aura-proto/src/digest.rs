//! HTTP request-line parsing and the HTTP Digest response.
use crate::md5;

/// Build an HTTP `Authorization: Digest ...` header value.
///
/// - `method` is `"POST"` (UPnP control calls are POSTs).
/// - `nc` is the nonce-count hex string (value `"00000001"`).
/// - `cnonce` is a client nonce; make it a random 16-hex string at call sites.
#[allow(clippy::too_many_arguments)]
pub fn digest_authz(
    user: &str,
    realm: &str,
    nonce: &str,
    uri: &str,
    qop: &str,
    method: &str,
    cnonce: &str,
    nc: &str,
    passwd: &str,
) -> String {
    let ha1 = md5::md5(format!("{user}:{realm}:{passwd}").as_bytes());
    let ha2 = md5::md5(format!("{method}:{uri}").as_bytes());
    let response = md5::md5(format!("{ha1}:{nonce}:{nc}:{cnonce}:{qop}:{ha2}").as_bytes());

    format!(
        "Digest username=\"{user}\", realm=\"{realm}\", nonce=\"{nonce}\", \
          uri=\"{uri}\", cnonce=\"{cnonce}\", nc={nc}, algorithm=MD5, \
          response=\"{response}\", qop=\"{qop}\""
    )
}

/// Parse a `WWW-Authenticate: Digest ...` challenge header into
/// `(realm, nonce, qop)`. Returns `None` if a required field is missing.
/// Values inside double quotes may contain spaces (e.g. `"HTTPS Access"`).
pub fn parse_challenge(header: &str) -> Option<(String, String, String)> {
    let realm = quoted(header, "realm=")?;
    let nonce = quoted(header, "nonce=")?;
    let qop = quoted(header, "qop=").unwrap_or_else(|| "auth".to_string());
    Some((realm, nonce, qop))
}

/// Pull a quoted or plain value for `name=` from a Digest header, respecting
/// spaces inside double quotes.
fn quoted(header: &str, name: &str) -> Option<String> {
    let after = header.split(name).nth(1)?;
    let after = after.trim_start();
    if after.starts_with('"') {
        let inner = after.strip_prefix('"')?.split('"').next()?.to_string();
        return Some(inner);
    }
    let val = after.split([' ', ',']).next()?.trim().to_string();
    if val.is_empty() {
        None
    } else {
        Some(val)
    }
}

pub fn make_cnonce(seed: u64) -> String {
    format!("{seed:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authz_is_deterministic_and_wellformed() {
        let h = digest_authz(
            "usb-test",
            "HTTPS Access",
            "server-nonce-1",
            "/upnp/control/aura",
            "auth",
            "POST",
            "client-nonce-1",
            "00000001",
            "usb-test-123",
        );
        assert!(h.starts_with("Digest "));
        assert!(h.contains("username=\"usb-test\""));
        assert!(h.contains("realm=\"HTTPS Access\""));
        assert!(h.contains("nonce=\"server-nonce-1\""));
        assert!(h.contains("uri=\"/upnp/control/aura\""));
        assert!(h.contains("nc=00000001"));
        assert!(h.contains("qop=\"auth\""));
        assert!(h.contains("response=\""));
        assert_eq!(h.matches('\n').count(), 0);
    }

    #[test]
    fn authz_differs_when_password_differs() {
        let a = digest_authz(
            "u", "&realm", "n", "/x", "auth", "POST", "c", "00000001", "p",
        );
        let b = digest_authz(
            "u", "&realm", "n", "/x", "auth", "POST", "c", "00000001", "q",
        );
        assert_ne!(a, b);
    }

    #[test]
    fn challenge_parses_standard_header() {
        let header = "Digest realm=\"HTTPS Access\", nonce=\"abcdef\", qop=\"auth\", algorithm=MD5";
        let (realm, nonce, qop) = parse_challenge(header).expect("parse");
        assert_eq!(realm, "HTTPS Access");
        assert_eq!(nonce, "abcdef");
        assert_eq!(qop, "auth");
    }

    #[test]
    fn make_cnonce_is_16_hex() {
        assert_eq!(make_cnonce(0x0123_4567_89ab_cdef), "0123456789abcdef");
        assert_eq!(make_cnonce(0), "0000000000000000");
    }
}
