//! PKCE code-challenge for the login handshake.
use aura_proto::md5::md5;

/// A single handshake: a random verifier + its md5 challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkce {
    verifier: Vec<u8>,
}

impl Pkce {
    /// Build a handshake from a known verifier (test / deterministic).
    pub fn with_verifier(verifier: Vec<u8>) -> Self {
        Self { verifier }
    }
    pub fn challenge(&self) -> String {
        md5(&self.verifier)
    }

    /// Does `presented_verifier` complete this challenge? (i.e. is it the
    /// verifier the caller was supposed to possess?)
    pub fn proves(&self, presented_verifier: &[u8]) -> bool {
        md5(presented_verifier) == self.challenge()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correct_verifier_proves() {
        let v = b"01234567-89ab-cdef-0123-456789abcdef";
        let p = Pkce::with_verifier(v.to_vec());
        assert!(p.proves(v));
    }

    #[test]
    fn wrong_verifier_fails() {
        let p = Pkce::with_verifier(b"secret-1".to_vec());
        // an attacker who never had the verifier cannot prove it
        assert!(!p.proves(b"secret-2"));
        assert!(!p.proves(b""));
    }

    #[test]
    fn challenge_is_the_md5_of_verifier() {
        let v = b"handshake-nonce";
        let p = Pkce::with_verifier(v.to_vec());
        assert_eq!(p.challenge(), md5(v));
    }

    #[test]
    fn distinct_verifiers_distinct_challenges() {
        let a = Pkce::with_verifier(b"nonce-A".to_vec());
        let b = Pkce::with_verifier(b"nonce-B".to_vec());
        // collisions of md5 over such inputs are astronomically unlikely
        assert_ne!(a.challenge(), b.challenge());
    }
}
