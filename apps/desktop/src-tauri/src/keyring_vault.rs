use keyring::{Entry, Error as KeyringError};
use pasta_core::{AuthenticatedSession, PastaError, SessionHandle, SessionSecret, SessionVault};

const KEYRING_SERVICE: &str = "dev.pasta.client.session";
const PAYLOAD_MAGIC: &[u8; 8] = b"PASTA\0\x01\0";
const HEADER_LEN: usize = 16;

#[derive(Clone, Copy, Debug, Default)]
pub struct KeyringSessionVault;

impl KeyringSessionVault {
    fn entry(service_id: &str) -> Result<Entry, PastaError> {
        if !valid_service_id(service_id) {
            return Err(PastaError::Session("invalid service identifier".into()));
        }
        Entry::new(KEYRING_SERVICE, service_id).map_err(|_| {
            PastaError::Session("operating-system credential store is unavailable".into())
        })
    }
}

#[async_trait::async_trait]
impl SessionVault for KeyringSessionVault {
    async fn save(
        &self,
        service_id: &str,
        secret: SessionSecret,
        expires_at_unix_seconds: Option<i64>,
    ) -> Result<AuthenticatedSession, PastaError> {
        let entry = Self::entry(service_id)?;
        let mut payload = Vec::with_capacity(HEADER_LEN + secret.expose().len());
        payload.extend_from_slice(PAYLOAD_MAGIC);
        payload.extend_from_slice(&expires_at_unix_seconds.unwrap_or(i64::MIN).to_be_bytes());
        payload.extend_from_slice(secret.expose());
        let result = entry.set_secret(&payload);
        zeroize::Zeroize::zeroize(&mut payload);
        result.map_err(|_| {
            PastaError::Session(
                "could not store session in the operating-system credential store".into(),
            )
        })?;

        Ok(AuthenticatedSession {
            service_id: service_id.to_string(),
            handle: SessionHandle(format!("keyring:{service_id}")),
            expires_at_unix_seconds,
        })
    }

    async fn load_secret(
        &self,
        session: &AuthenticatedSession,
    ) -> Result<Option<SessionSecret>, PastaError> {
        if session.handle.0 != format!("keyring:{}", session.service_id) {
            return Err(PastaError::Session(
                "session handle does not match service".into(),
            ));
        }
        let entry = Self::entry(&session.service_id)?;
        let mut payload = match entry.get_secret() {
            Ok(payload) => payload,
            Err(KeyringError::NoEntry) => return Ok(None),
            Err(_) => {
                return Err(PastaError::Session(
                    "could not read the operating-system credential store".into(),
                ));
            }
        };
        if payload.len() < HEADER_LEN || &payload[..PAYLOAD_MAGIC.len()] != PAYLOAD_MAGIC {
            zeroize::Zeroize::zeroize(&mut payload);
            return Err(PastaError::Session(
                "stored session data has an invalid format".into(),
            ));
        }
        let expiry_bytes: [u8; 8] = payload[8..16]
            .try_into()
            .map_err(|_| PastaError::Session("stored session data has an invalid format".into()))?;
        let expiry = i64::from_be_bytes(expiry_bytes);
        if expiry != i64::MIN && expiry <= unix_now() {
            zeroize::Zeroize::zeroize(&mut payload);
            self.remove(&session.service_id).await?;
            return Ok(None);
        }
        let secret = SessionSecret::new(payload[HEADER_LEN..].to_vec());
        zeroize::Zeroize::zeroize(&mut payload);
        Ok(Some(secret))
    }

    async fn remove(&self, service_id: &str) -> Result<(), PastaError> {
        let entry = Self::entry(service_id)?;
        match entry.delete_credential() {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(_) => Err(PastaError::Session(
                "could not remove session from the operating-system credential store".into(),
            )),
        }
    }
}

fn valid_service_id(service_id: &str) -> bool {
    !service_id.is_empty()
        && service_id.len() <= 48
        && service_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
