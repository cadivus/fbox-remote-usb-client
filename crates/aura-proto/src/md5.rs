//! FIPS-180-1 MD5, used by the HTTP Digest step.
use md5::{Digest, Md5};

/// Compute MD5 as lowercase hexadecimal.
#[must_use]
pub fn md5(message: &[u8]) -> String {
    format!("{:x}", Md5::digest(message))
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
