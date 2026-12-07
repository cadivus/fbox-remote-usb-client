//! SOAP request and response framing for the control service.
use crate::digest;
pub const SOAP_NS: &str = "urn:schemas-any-com:service:aura:1";

/// Build the SOAP envelope body for `action`, carrying optional string `arg`.
pub fn soap_envelope(action: &str, arg: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n\
  <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
  s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
  <s:Body><u:{action} xmlns:u=\"{ns}\">{arg}</u:{action}></s:Body></s:Envelope>",
        ns = SOAP_NS,
    )
}

/// Extract an integer `<errorCode>`/`<errorDescription>` pair from a SOAP fault.
pub fn parse_soap_error(text: &str) -> Option<(i32, String)> {
    let code = tag_value(text, "errorCode")?.parse::<i32>().ok()?;
    let desc = tag_value(text, "errorDescription")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    Some((code, desc))
}
pub fn parse_soap_values(text: &str) -> Vec<(String, String)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let lt = match text[i..].find('<') {
            Some(rel) => i + rel,
            None => break,
        };
        if lt + 1 >= bytes.len() {
            break;
        }
        let gt = match text[lt + 1..].find('>') {
            Some(rel) => lt + 1 + rel,
            None => break,
        };
        let tag = &text[lt + 1..gt];
        // skip closing / void / namespaced / attribute-bearing tags
        if tag.is_empty()
            || tag.starts_with('/')
            || tag.ends_with('/')
            || tag.contains(':')
            || tag.contains(' ')
            || tag.contains('=')
        {
            i = gt + 1;
            continue;
        }
        let name = tag.to_string();
        let close = format!("</{name}>");
        let rest = &text[gt + 1..];
        if let Some(rel) = rest.find(close.as_str()) {
            let val = rest[..rel].trim().to_string();
            out.push((name.clone(), val));
            i = gt + 1 + rel + close.len();
        } else {
            i = gt + 1;
        }
    }
    out
}

/// Extract a single `<name>…</name>` value, trimmed.
fn tag_value(text: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(open.as_str())? + open.len();
    let end = text[start..].find(close.as_str())? + start;
    Some(text[start..end].trim().to_string())
}

/// Build a `Digest` `Authorization` header from a 401 challenge.
pub fn authorization(
    user: &str,
    passwd: &str,
    challenge: &str,
    uri: &str,
    cnonce: &str,
) -> Option<String> {
    let (realm, nonce, qop) = digest::parse_challenge(challenge)?;
    Some(digest::digest_authz(
        user, &realm, &nonce, uri, &qop, "POST", cnonce, "00000001", passwd,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_wraps_action() {
        let e = soap_envelope("GetVersion", "");
        assert!(e.contains("urn:schemas-any-com:service:aura:1"));
        assert!(e.contains("<u:GetVersion xmlns:u=\""));
        assert!(e.contains("</u:GetVersion>"));
        assert!(e.contains("<s:Body>"));
    }

    #[test]
    fn envelope_carries_arg() {
        let e = soap_envelope("ConnectDevice", "00");
        // the arg sits between the action's content and its close tag
        assert!(e.contains(">00</u:ConnectDevice>"));
        assert!(e.contains("<u:ConnectDevice "));
    }

    #[test]
    fn parses_error_code() {
        let fault = "<s:Fault><faultcode>s:Client</faultcode><\
             <u:UPnPError xmlns:u=\"urn:schemas-any-com:service:aura:1\">\
             <errorCode>714</errorCode><errorDescription>leaked claim</\
           errorDescription></u:UPnPError></s:Fault>";
        let (code, desc) = parse_soap_error(fault).expect("error present");
        assert_eq!(code, 714);
        assert_eq!(desc, "leaked claim");
    }

    #[test]
    fn parses_plain_values() {
        let body = "\n<u:GetVersionResponse><Version>175.08.25</Version>\
             <DeviceId>0x0021</DeviceId></u:GetVersionResponse>\n";
        let pairs = parse_soap_values(body);
        let got = |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(got("Version").as_deref(), Some("175.08.25"));
        assert_eq!(got("DeviceId").as_deref(), Some("0x0021"));
    }

    #[test]
    fn authorization_from_challenge() {
        let challenge = "Digest realm=\"HTTPS Access\", nonce=\"servernonce\", qop=\"\
          auth\", algorithm=MD5";
        let h = authorization(
            "usb-test",
            "usb-test-123",
            challenge,
            "/upnp/control/aura",
            "clientnonce1",
        )
        .expect("build auth");
        assert!(h.contains("username=\"usb-test\""));
        assert!(h.contains("nonce=\"servernonce\""));
        assert!(h.contains("uri=\"/upnp/control/aura\""));
        assert!(h.contains("nc=00000001"));
    }
}
