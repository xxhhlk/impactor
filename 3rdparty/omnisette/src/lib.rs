//! A library to generate "anisette" data. Docs are coming soon.
//!
//! If you want an async API, enable the `async` feature.
//!
//! If you want remote anisette, make sure the `remote-anisette` feature is enabled. (it's currently on by default)

use crate::adi_proxy::{ADIProxyAnisetteProvider, ConfigurableADIProxy};
use crate::anisette_headers_provider::AnisetteHeadersProvider;
use adi_proxy::ADIError;
use std::io;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub mod adi_proxy;
pub mod anisette_headers_provider;
pub mod store_services_core;

#[cfg(feature = "remote-anisette-v3")]
pub mod remote_anisette_v3;

#[allow(dead_code)]
pub struct AnisetteHeaders;

#[allow(dead_code)]
#[derive(Debug, Error)]
pub enum AnisetteError {
    #[allow(dead_code)]
    #[error("Unsupported device")]
    UnsupportedDevice,
    #[error("Invalid argument {0}")]
    InvalidArgument(String),
    #[error("Anisette not provisioned!")]
    AnisetteNotProvisioned,
    #[error("Plist serialization error {0}")]
    PlistError(#[from] plist::Error),
    #[error("Request Error {0}")]
    ReqwestError(#[from] reqwest::Error),
    #[cfg(feature = "remote-anisette-v3")]
    #[error("Provisioning socket error {0}")]
    WsError(#[from] tokio_tungstenite::tungstenite::error::Error),
    #[cfg(feature = "remote-anisette-v3")]
    #[error("JSON error {0}")]
    SerdeError(#[from] serde_json::Error),
    #[error("Invalid response: {0}")]
    InvalidResponse(String),
    #[error("Remote server error: {0}")]
    RemoteError(String),
    #[error("IO error {0}")]
    IOError(#[from] io::Error),
    #[error("ADI error {0}")]
    ADIError(#[from] ADIError),
    #[error("Invalid library format")]
    InvalidLibraryFormat,
    #[error("Misc")]
    Misc,
    #[error("Missing Libraries")]
    MissingLibraries,
    #[error("{0}")]
    Anyhow(#[from] anyhow::Error),
}

pub const DEFAULT_ANISETTE_URL: &str = "https://ani.f1sh.me/";

pub const DEFAULT_ANISETTE_URL_V3: &str = "https://mac-ani.jkcoxson.com";

pub(crate) const STIKSTORE_ANISETTE_URL: &str = "https://ani3.stikstore.app";
pub(crate) const SIDESTORE_ANISETTE_URL: &str = "https://new.ani.sidestore.io";
pub(crate) const JKCOXSON_ANISETTE_URL: &str = "https://ani.jkcoxson.com";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "remote-anisette-v3",
    derive(serde::Serialize, serde::Deserialize)
)]
pub enum AnisetteServer {
    #[default]
    Auto,
    Stikstore,
    JkcoxsonMac,
    SideStore,
    Jkcoxson,
}

impl AnisetteServer {
    pub(crate) fn url(self) -> &'static str {
        match self {
            AnisetteServer::Auto | AnisetteServer::Stikstore => STIKSTORE_ANISETTE_URL,
            AnisetteServer::JkcoxsonMac => DEFAULT_ANISETTE_URL_V3,
            AnisetteServer::SideStore => SIDESTORE_ANISETTE_URL,
            AnisetteServer::Jkcoxson => JKCOXSON_ANISETTE_URL,
        }
    }

    /// Returns the full path of the ADI state file used for this server.
    pub fn state_path(self, base: &Path) -> PathBuf {
        match self {
            AnisetteServer::Auto | AnisetteServer::Stikstore => base.join("state-stikstore.plist"),
            AnisetteServer::JkcoxsonMac => base.join("state.plist"),
            AnisetteServer::SideStore => base.join("state-sidestore.plist"),
            AnisetteServer::Jkcoxson => base.join("state-jkcoxson.plist"),
        }
    }
}

fn resolve_remote_server(server: AnisetteServer) -> AnisetteServer {
    match server {
        AnisetteServer::Auto => AnisetteServer::Stikstore,
        server => server,
    }
}

#[derive(Clone, Debug)]
pub struct AnisetteConfiguration {
    anisette_url: String,
    configuration_path: PathBuf,
    macos_serial: String,
    server: AnisetteServer,
}

impl Default for AnisetteConfiguration {
    fn default() -> Self {
        AnisetteConfiguration::new()
    }
}

impl AnisetteConfiguration {
    pub fn new() -> AnisetteConfiguration {
        AnisetteConfiguration {
            anisette_url: DEFAULT_ANISETTE_URL.to_string(),
            configuration_path: PathBuf::new(),
            macos_serial: "0".to_string(),
            server: AnisetteServer::Auto,
        }
    }

    pub fn anisette_url(&self) -> &String {
        &self.anisette_url
    }

    pub fn configuration_path(&self) -> &PathBuf {
        &self.configuration_path
    }

    pub fn server(&self) -> AnisetteServer {
        self.server
    }

    pub fn set_anisette_url(mut self, anisette_url: String) -> AnisetteConfiguration {
        self.anisette_url = anisette_url;
        self
    }

    pub fn set_macos_serial(mut self, macos_serial: String) -> AnisetteConfiguration {
        self.macos_serial = macos_serial;
        self
    }

    pub fn set_configuration_path(mut self, configuration_path: PathBuf) -> AnisetteConfiguration {
        self.configuration_path = configuration_path;
        self
    }

    pub fn with_server(mut self, server: AnisetteServer) -> AnisetteConfiguration {
        self.server = server;
        self
    }
}

pub enum AnisetteHeadersProviderType {
    Local,
    Remote,
}

pub struct AnisetteHeadersProviderRes {
    pub provider: Box<dyn AnisetteHeadersProvider>,
    pub provider_type: AnisetteHeadersProviderType,
}

impl AnisetteHeadersProviderRes {
    pub fn local(provider: Box<dyn AnisetteHeadersProvider>) -> AnisetteHeadersProviderRes {
        AnisetteHeadersProviderRes {
            provider,
            provider_type: AnisetteHeadersProviderType::Local,
        }
    }

    pub fn remote(provider: Box<dyn AnisetteHeadersProvider>) -> AnisetteHeadersProviderRes {
        AnisetteHeadersProviderRes {
            provider,
            provider_type: AnisetteHeadersProviderType::Remote,
        }
    }
}

impl AnisetteHeaders {
    pub fn get_anisette_headers_provider(
        configuration: AnisetteConfiguration,
    ) -> Result<AnisetteHeadersProviderRes, AnisetteError> {
        match configuration.server() {
            AnisetteServer::Auto => {
                match AnisetteHeaders::get_ssc_anisette_headers_provider(configuration.clone()) {
                    Ok(provider) => Ok(provider),
                    Err(_local_error) => {
                        #[cfg(feature = "remote-anisette-v3")]
                        {
                            log::debug!(
                                "Local anisette initialization failed, falling back to Stikstore: {_local_error}"
                            );
                            AnisetteHeaders::get_remote_anisette_headers_provider(
                                configuration,
                                resolve_remote_server(AnisetteServer::Auto),
                            )
                        }
                        #[cfg(not(feature = "remote-anisette-v3"))]
                        {
                            Err(_local_error)
                        }
                    }
                }
            }
            server => {
                #[cfg(feature = "remote-anisette-v3")]
                {
                    AnisetteHeaders::get_remote_anisette_headers_provider(
                        configuration,
                        resolve_remote_server(server),
                    )
                }
                #[cfg(not(feature = "remote-anisette-v3"))]
                {
                    let _ = configuration;
                    Err(AnisetteError::InvalidArgument(format!(
                        "Anisette server {server:?} requires the remote-anisette-v3 feature"
                    )))
                }
            }
        }
    }

    #[cfg(feature = "remote-anisette-v3")]
    fn get_remote_anisette_headers_provider(
        configuration: AnisetteConfiguration,
        server: AnisetteServer,
    ) -> Result<AnisetteHeadersProviderRes, AnisetteError> {
        Ok(AnisetteHeadersProviderRes::remote(Box::new(
            remote_anisette_v3::RemoteAnisetteProviderV3::for_server(
                server,
                configuration.configuration_path().clone(),
                configuration.macos_serial.clone(),
            ),
        )))
    }

    pub fn get_ssc_anisette_headers_provider(
        configuration: AnisetteConfiguration,
    ) -> Result<AnisetteHeadersProviderRes, AnisetteError> {
        let mut ssc_adi_proxy = store_services_core::StoreServicesCoreADIProxy::new(
            configuration.configuration_path(),
        )?;
        let config_path = configuration.configuration_path();
        ssc_adi_proxy.set_provisioning_path(config_path.to_str().ok_or(
            AnisetteError::InvalidArgument("configuration.configuration_path".to_string()),
        )?)?;
        Ok(AnisetteHeadersProviderRes::local(Box::new(
            ADIProxyAnisetteProvider::new(ssc_adi_proxy, config_path.to_path_buf())?,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_remote_server;
    #[cfg(not(feature = "async"))]
    use crate::AnisetteError;
    use crate::{AnisetteConfiguration, AnisetteServer};
    #[cfg(feature = "remote-anisette-v3")]
    use crate::{AnisetteHeaders, AnisetteHeadersProviderType};
    use log::LevelFilter;
    use simplelog::{ColorChoice, ConfigBuilder, TermLogger, TerminalMode};
    use std::path::Path;
    #[cfg(feature = "remote-anisette-v3")]
    use std::path::PathBuf;

    pub fn init_logger() {
        if TermLogger::init(
            LevelFilter::Trace,
            ConfigBuilder::new()
                .set_target_level(LevelFilter::Error)
                .add_filter_allow_str("omnisette")
                .build(),
            TerminalMode::Mixed,
            ColorChoice::Auto,
        )
        .is_ok()
        {}
    }

    #[cfg(not(feature = "async"))]
    #[ignore = "requires network access"]
    #[test]
    fn fetch_anisette_auto() -> Result<(), AnisetteError> {
        use crate::AnisetteHeaders;
        use log::info;
        use std::path::PathBuf;

        crate::tests::init_logger();

        let mut provider = AnisetteHeaders::get_anisette_headers_provider(
            AnisetteConfiguration::new()
                .set_configuration_path(PathBuf::new().join("anisette_test")),
        )?;
        info!(
            "Headers: {:?}",
            provider.provider.get_authentication_headers()?
        );
        Ok(())
    }

    #[test]
    fn default_server_is_auto() {
        assert_eq!(AnisetteServer::default(), AnisetteServer::Auto);
        assert_eq!(
            AnisetteConfiguration::default().server(),
            AnisetteServer::Auto
        );
    }

    #[test]
    fn server_urls_match_expected_servers() {
        assert_eq!(AnisetteServer::Auto.url(), "https://ani3.stikstore.app");
        assert_eq!(
            AnisetteServer::Stikstore.url(),
            "https://ani3.stikstore.app"
        );
        assert_eq!(
            AnisetteServer::JkcoxsonMac.url(),
            "https://mac-ani.jkcoxson.com"
        );
        assert_eq!(
            AnisetteServer::SideStore.url(),
            "https://new.ani.sidestore.io"
        );
        assert_eq!(AnisetteServer::Jkcoxson.url(), "https://ani.jkcoxson.com");
    }

    #[test]
    fn remote_server_resolution_falls_back_to_stikstore_for_auto() {
        assert_eq!(
            resolve_remote_server(AnisetteServer::Auto),
            AnisetteServer::Stikstore
        );
        assert_eq!(
            resolve_remote_server(AnisetteServer::Stikstore),
            AnisetteServer::Stikstore
        );
        assert_eq!(
            resolve_remote_server(AnisetteServer::JkcoxsonMac),
            AnisetteServer::JkcoxsonMac
        );
        assert_eq!(
            resolve_remote_server(AnisetteServer::SideStore),
            AnisetteServer::SideStore
        );
        assert_eq!(
            resolve_remote_server(AnisetteServer::Jkcoxson),
            AnisetteServer::Jkcoxson
        );
    }

    #[test]
    fn with_server_selects_manual_server() {
        let configuration = AnisetteConfiguration::new().with_server(AnisetteServer::SideStore);
        assert_eq!(configuration.server(), AnisetteServer::SideStore);
    }

    #[test]
    fn state_paths_are_isolated_per_server() {
        let base = Path::new("anisette-state-base");
        assert_eq!(
            AnisetteServer::JkcoxsonMac.state_path(base),
            base.join("state.plist")
        );
        assert_eq!(
            AnisetteServer::Auto.state_path(base),
            AnisetteServer::Stikstore.state_path(base)
        );
        assert_eq!(
            AnisetteServer::Auto.state_path(base),
            base.join("state-stikstore.plist")
        );
        assert_eq!(
            AnisetteServer::SideStore.state_path(base),
            base.join("state-sidestore.plist")
        );
        assert_eq!(
            AnisetteServer::Jkcoxson.state_path(base),
            base.join("state-jkcoxson.plist")
        );

        let paths = [
            AnisetteServer::Stikstore.state_path(base),
            AnisetteServer::JkcoxsonMac.state_path(base),
            AnisetteServer::SideStore.state_path(base),
            AnisetteServer::Jkcoxson.state_path(base),
        ];
        for (index, path) in paths.iter().enumerate() {
            for other in &paths[index + 1..] {
                assert_ne!(path, other);
            }
        }
    }

    #[cfg(feature = "remote-anisette-v3")]
    #[test]
    fn server_serde_roundtrip() {
        let servers = [
            AnisetteServer::Auto,
            AnisetteServer::Stikstore,
            AnisetteServer::JkcoxsonMac,
            AnisetteServer::SideStore,
            AnisetteServer::Jkcoxson,
        ];
        for server in servers {
            let serialized = serde_json::to_string(&server).expect("serialize server");
            let deserialized: AnisetteServer =
                serde_json::from_str(&serialized).expect("deserialize server");
            assert_eq!(deserialized, server);
        }
    }

    #[cfg(feature = "remote-anisette-v3")]
    #[test]
    fn auto_falls_back_to_remote_when_local_init_fails() {
        let base = unique_temp_dir("omnisette-auto-fallback");
        let configuration = AnisetteConfiguration::new()
            .set_configuration_path(base.clone())
            .with_server(AnisetteServer::Auto);

        let provider = AnisetteHeaders::get_anisette_headers_provider(configuration)
            .expect("auto server should fall back to remote");
        assert!(matches!(
            provider.provider_type,
            AnisetteHeadersProviderType::Remote
        ));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(feature = "remote-anisette-v3")]
    #[test]
    fn manual_server_skips_local_initialization() {
        let base = unique_temp_dir("omnisette-manual-remote");
        let configuration = AnisetteConfiguration::new()
            .set_configuration_path(base.clone())
            .with_server(AnisetteServer::Jkcoxson);

        let provider = AnisetteHeaders::get_anisette_headers_provider(configuration)
            .expect("manual server should build remote provider");
        assert!(matches!(
            provider.provider_type,
            AnisetteHeadersProviderType::Remote
        ));
        assert!(!base.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(feature = "remote-anisette-v3")]
    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!("{prefix}-{}-{nonce}", std::process::id()))
    }
}
