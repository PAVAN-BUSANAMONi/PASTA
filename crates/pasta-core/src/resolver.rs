use async_trait::async_trait;
use url::Url;

use crate::{
    AuthenticationMode, AuthenticationRequest, AuthenticationResult, PastaError, ProtectionStatus,
    ResolvedTitle, ServiceAdapter, ServiceDescriptor, SessionVault, TitleReference,
};

pub const DEMO_SERVICE_ID: &str = "demo";
pub const DEMO_FIXTURE_TITLE: &str = "clear-hls-demo";
pub const DEMO_FIXTURE_URL: &str = "http://127.0.0.1:4174/master.m3u8";

#[derive(Clone, Copy, Debug, Default)]
pub struct DemoAdapter;

#[async_trait]
impl ServiceAdapter for DemoAdapter {
    fn descriptor(&self) -> ServiceDescriptor {
        ServiceDescriptor {
            id: DEMO_SERVICE_ID.into(),
            display_name: "Local clear-media demo".into(),
            authentication_mode: AuthenticationMode::None,
            enabled: true,
            note: "Resolves the local fixture title or a direct HLS/DASH manifest URL.".into(),
        }
    }

    async fn begin_authentication(
        &self,
        request: AuthenticationRequest,
        _vault: &dyn SessionVault,
    ) -> Result<AuthenticationResult, PastaError> {
        if request.service_id != DEMO_SERVICE_ID {
            return Err(PastaError::AdapterUnavailable(request.service_id));
        }
        Ok(AuthenticationResult::NotRequired)
    }

    async fn resolve_title(
        &self,
        reference: TitleReference,
        _session: Option<&crate::AuthenticatedSession>,
    ) -> Result<ResolvedTitle, PastaError> {
        if reference.service_id != DEMO_SERVICE_ID {
            return Err(PastaError::AdapterUnavailable(reference.service_id));
        }

        let trimmed = reference.input.trim();
        let (canonical_url, display_title) = if is_demo_title(trimmed) {
            (DEMO_FIXTURE_URL.to_string(), "Clear HLS demo".to_string())
        } else {
            let parsed = Url::parse(trimmed).map_err(|_| PastaError::InvalidUrl)?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(PastaError::InvalidUrl);
            }
            let path = parsed.path().to_ascii_lowercase();
            if !path.ends_with(".m3u8") && !path.ends_with(".mpd") {
                return Err(PastaError::UnsupportedManifest);
            }
            let name = parsed
                .path_segments()
                .and_then(|mut segments| segments.next_back())
                .filter(|name| !name.is_empty())
                .unwrap_or("media manifest");
            let title = name
                .strip_suffix(".m3u8")
                .or_else(|| name.strip_suffix(".mpd"))
                .unwrap_or(name)
                .replace(['-', '_'], " ");
            (parsed.to_string(), title)
        };

        Ok(ResolvedTitle {
            service_id: DEMO_SERVICE_ID.into(),
            canonical_url: canonical_url.clone(),
            display_title,
            manifest_url: Some(canonical_url),
            protection: ProtectionStatus::Unknown,
        })
    }
}

fn is_demo_title(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        DEMO_FIXTURE_TITLE | "demo" | "pasta demo"
    )
}

#[cfg(test)]
mod tests {
    use super::{DEMO_FIXTURE_URL, DemoAdapter};
    use crate::{
        AuthenticatedSession, PastaError, ServiceAdapter, SessionSecret, SessionVault,
        TitleReference,
    };
    use async_trait::async_trait;

    fn reference(input: &str) -> TitleReference {
        TitleReference {
            service_id: "demo".into(),
            input: input.into(),
            title_hint: None,
        }
    }

    #[tokio::test]
    async fn demo_title_resolves_to_controlled_fixture() {
        let resolved = DemoAdapter
            .resolve_title(reference("clear-hls-demo"), None)
            .await
            .unwrap();
        assert_eq!(resolved.manifest_url.as_deref(), Some(DEMO_FIXTURE_URL));
        assert_eq!(resolved.display_title, "Clear HLS demo");
        assert_eq!(resolved.protection, crate::ProtectionStatus::Unknown);
    }

    #[tokio::test]
    async fn direct_dash_url_resolves_without_exposing_query_as_title() {
        let resolved = DemoAdapter
            .resolve_title(
                reference("https://media.example/watch/current.mpd?token=secret"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(resolved.display_title, "current");
        assert!(resolved.manifest_url.unwrap().contains("token=secret"));
    }

    #[tokio::test]
    async fn unsupported_url_scheme_is_rejected() {
        let result = DemoAdapter
            .resolve_title(reference("file:///movie.m3u8"), None)
            .await;
        assert!(result.is_err());
    }

    struct UnusedVault;

    #[async_trait]
    impl SessionVault for UnusedVault {
        async fn save(
            &self,
            _service_id: &str,
            _secret: SessionSecret,
            _expires_at_unix_seconds: Option<i64>,
        ) -> Result<AuthenticatedSession, PastaError> {
            panic!("the demo adapter must not save a session")
        }

        async fn load_secret(
            &self,
            _session: &AuthenticatedSession,
        ) -> Result<Option<SessionSecret>, PastaError> {
            panic!("the demo adapter must not read a session")
        }

        async fn remove(&self, _service_id: &str) -> Result<(), PastaError> {
            panic!("the demo adapter must not remove a session")
        }
    }

    #[tokio::test]
    async fn enabled_demo_adapter_conforms_to_catalog_and_requires_no_login() {
        use crate::{AuthenticationRequest, AuthenticationResult, initial_service_catalog};
        let adapter = DemoAdapter;
        let descriptor = adapter.descriptor();
        assert_eq!(descriptor.id, "demo");
        assert!(descriptor.enabled);
        assert_eq!(
            initial_service_catalog()
                .into_iter()
                .find(|service| service.id == descriptor.id)
                .unwrap(),
            descriptor
        );
        assert_eq!(
            adapter
                .begin_authentication(
                    AuthenticationRequest {
                        service_id: "demo".into(),
                        return_uri: String::new(),
                    },
                    &UnusedVault,
                )
                .await
                .unwrap(),
            AuthenticationResult::NotRequired
        );
        for service in initial_service_catalog()
            .into_iter()
            .filter(|service| service.id != "demo")
        {
            assert!(
                !service.enabled,
                "external adapter {} must stay disabled",
                service.id
            );
        }
    }
}
