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
    pub fn chars(&self) -> usize {
        self.0.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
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
