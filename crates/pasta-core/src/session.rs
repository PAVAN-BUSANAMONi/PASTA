use async_trait::async_trait;
use zeroize::Zeroize;

use crate::PastaError;

/// An opaque reference to a secret held by an OS-backed credential provider.
/// Access tokens, cookies, and passwords must never appear in this value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionHandle(pub String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedSession {
    pub service_id: String,
    pub handle: SessionHandle,
    pub expires_at_unix_seconds: Option<i64>,
}

/// In-memory credential material. It is deliberately not serializable or
/// clonable, and its backing bytes are cleared when the value is dropped.
pub struct SessionSecret(Vec<u8>);

impl SessionSecret {
    pub fn new(secret: Vec<u8>) -> Self {
        Self(secret)
    }

    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for SessionSecret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SessionSecret([REDACTED])")
    }
}

impl Drop for SessionSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[async_trait]
pub trait SessionVault: Send + Sync {
    async fn save(
        &self,
        service_id: &str,
        secret: SessionSecret,
        expires_at_unix_seconds: Option<i64>,
    ) -> Result<AuthenticatedSession, PastaError>;
    async fn load_secret(
        &self,
        session: &AuthenticatedSession,
    ) -> Result<Option<SessionSecret>, PastaError>;
    async fn remove(&self, service_id: &str) -> Result<(), PastaError>;
}

#[cfg(test)]
mod tests {
    use super::SessionSecret;

    #[test]
    fn secret_debug_output_is_redacted() {
        let secret = SessionSecret::new(b"sample-token-must-not-leak".to_vec());
        assert_eq!(format!("{secret:?}"), "SessionSecret([REDACTED])");
    }
}
