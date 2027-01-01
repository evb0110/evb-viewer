//! Zeroizing secret text for password fields and trust-boundary handoffs.

/// The PDF engine's ceiling for a password, in UTF-8 bytes (`PDF_DECRYPT_PASSWORD_MAX_BYTES`).
pub const MAX_PASSWORD_BYTES: usize = 4_095;

/// A typed password. Its bytes are wiped when it is dropped; it has no `Debug` or `Display`.
#[derive(Default)]
pub struct Secret(String);

impl Secret {
    pub fn from_owned(text: String) -> Self {
        Self(text)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn push(&mut self, text: &str) -> bool {
        if self.0.len() + text.len() <= MAX_PASSWORD_BYTES {
            self.0.push_str(text);
            true
        } else {
            false
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pop(&mut self) {
        self.0.pop();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn chars(&self) -> usize {
        self.0.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Moves the typed password out, leaving this one empty.
    #[cfg(any(test, feature = "test-support"))]
    pub fn take(&mut self) -> Self {
        Self(std::mem::take(&mut self.0))
    }
}

pub fn wipe_string(text: &mut String) {
    // SAFETY: zero bytes are valid UTF-8, and the string is emptied right after.
    unsafe { text.as_bytes_mut().fill(0) };
    text.clear();
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe_string(&mut self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_wipes_and_enforces_byte_limit() {
        let mut s = String::from("pw");
        wipe_string(&mut s);
        assert!(s.is_empty());

        let mut secret = Secret::default();
        assert!(secret.is_empty());
        assert!(secret.push(&"a".repeat(MAX_PASSWORD_BYTES)));
        assert!(!secret.push("b"));
        assert_eq!(secret.chars(), MAX_PASSWORD_BYTES);
        assert_eq!(secret.expose().len(), MAX_PASSWORD_BYTES);
        let taken = secret.take();
        assert!(secret.is_empty());
        assert_eq!(taken.chars(), MAX_PASSWORD_BYTES);
    }
}
