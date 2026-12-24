use async_trait::async_trait;

use crate::{
    AuthenticatedSession, AuthenticationMode, PastaError, ResolvedTitle, ServiceDescriptor,
    SessionVault, TitleReference,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticationRequest {
    pub service_id: String,
    pub return_uri: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthenticationResult {
    NotRequired,
    BrowserOpened,
    Completed(AuthenticatedSession),
}

/// A service-specific integration. Implementations may resolve metadata and
/// establish a legitimate user session, but cannot bypass the core policy gate.
#[async_trait]
pub trait ServiceAdapter: Send + Sync {
    fn descriptor(&self) -> ServiceDescriptor;

    async fn begin_authentication(
        &self,
        request: AuthenticationRequest,
        vault: &dyn SessionVault,
    ) -> Result<AuthenticationResult, PastaError>;

    async fn resolve_title(
        &self,
        reference: TitleReference,
        session: Option<&AuthenticatedSession>,
    ) -> Result<ResolvedTitle, PastaError>;
}

pub fn initial_service_catalog() -> Vec<ServiceDescriptor> {
    vec![
        ServiceDescriptor {
            id: "demo".into(),
            display_name: "Local clear-media demo".into(),
            authentication_mode: AuthenticationMode::None,
            enabled: true,
            note: "Resolves the local fixture title or a direct HLS/DASH manifest URL.".into(),
        },
        ServiceDescriptor {
            id: "amazon".into(),
            display_name: "Amazon".into(),
            authentication_mode: AuthenticationMode::BrowserSession,
            enabled: false,
            note: "Placeholder only; requires separate authorized adapter review.".into(),
        },
        ServiceDescriptor {
            id: "jiohotstar".into(),
            display_name: "JioHotstar".into(),
            authentication_mode: AuthenticationMode::BrowserSession,
            enabled: false,
            note: "Placeholder only; requires separate authorized adapter review.".into(),
        },
    ]
}
