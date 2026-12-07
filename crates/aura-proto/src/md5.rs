//! FIPS-180-1 MD5, used by the HTTP Digest step.
#[must_use]
pub fn md5(msg: &[u8]) -> String {
    openssl_md5(msg)
}

/// Compute MD5 as hex via `openssl dgst -hex`, stripping the filename label.
#[must_use]
fn openssl_md5(msg: &[u8]) -> String {
    use std::io::Write;
    let mut child = std::process::Command::new("openssl")
        .args(["dgst", "-hex", "-md5"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("openssl executable not found on PATH");
    if let Some(mut sd) = child.stdin.take() {
        sd.write_all(msg).unwrap_or_default();
    }
    let out = child.wait_with_output().expect("openssl exited with error");
    let s = String::from_utf8_lossy(&out.stdout);
    // openssl prints " MD5(filename)= hex" and "MD5(stdin file ...)= hex"; take the hex token.
    s.split('=')
        .next_back()
        .unwrap_or_default()
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        assert_eq!(md5(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(
            md5(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
    }
}
