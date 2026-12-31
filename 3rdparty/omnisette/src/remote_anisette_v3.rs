// Implementing the SideStore Anisette v3 protocol

use std::{collections::HashMap, fs, io::Cursor, path::PathBuf, time::Duration};

use crate::adi_proxy::LOOKUP_CLIENT_INFO;
use crate::anisette_headers_provider::AnisetteHeadersProvider;
use crate::{AnisetteError, AnisetteServer};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose;
use chrono::{DateTime, SubsecRound, Utc};
use futures_util::{SinkExt, stream::StreamExt};
use log::debug;
use plist::{Data, Dictionary};
use reqwest::{Client, ClientBuilder, RequestBuilder};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use uuid::Uuid;

const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REMOTE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

fn body_snippet(body: &str) -> String {
    let trimmed = body.trim();
    let mut snippet: String = trimmed.chars().take(400).collect();
    if trimmed.chars().count() > 400 {
        snippet.push_str("...");
    }
    snippet
}

fn plist_to_string<T: serde::Serialize>(value: &T) -> Result<String, plist::Error> {
    plist_to_buf(value).map(|val| String::from_utf8(val).unwrap())
}

fn plist_to_buf<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, plist::Error> {
    let mut buf: Vec<u8> = Vec::new();
    let writer = Cursor::new(&mut buf);
    plist::to_writer_xml(writer, &value)?;
    Ok(buf)
}

fn bin_serialize<S>(x: &[u8], s: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    s.serialize_bytes(x)
}

fn bin_serialize_opt<S>(x: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    x.clone().map(|i| Data::new(i)).serialize(s)
}

fn bin_deserialize_opt<'de, D>(d: D) -> Result<Option<Vec<u8>>, D::Error>
where
    D: Deserializer<'de>,
{
    let s: Option<Data> = Deserialize::deserialize(d)?;
    Ok(s.map(|i| i.into()))
}

fn bin_deserialize_16<'de, D>(d: D) -> Result<[u8; 16], D::Error>
where
    D: Deserializer<'de>,
{
    let s: Data = Deserialize::deserialize(d)?;
    let s: Vec<u8> = s.into();
    s.try_into()
        .map_err(|_| <D::Error as serde::de::Error>::custom("keychain_identifier must be 16 bytes"))
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        write!(&mut s, "{:02x}", b).unwrap();
    }
    s
}
fn base64_encode(data: &[u8]) -> String {
    general_purpose::STANDARD.encode(data)
}

fn base64_decode(data: &str) -> Result<Vec<u8>, AnisetteError> {
    general_purpose::STANDARD
        .decode(data.trim())
        .map_err(|err| AnisetteError::InvalidResponse(format!("invalid base64: {err}")))
}

#[derive(Deserialize)]
struct AnisetteClientInfo {
    client_info: String,
    user_agent: String,
}

#[derive(Serialize, Deserialize)]
pub struct AnisetteState {
    #[serde(
        serialize_with = "bin_serialize",
        deserialize_with = "bin_deserialize_16"
    )]
    keychain_identifier: [u8; 16],
    #[serde(
        serialize_with = "bin_serialize_opt",
        deserialize_with = "bin_deserialize_opt"
    )]
    adi_pb: Option<Vec<u8>>,
}

impl Default for AnisetteState {
    fn default() -> Self {
        AnisetteState {
            keychain_identifier: rand::random::<[u8; 16]>(),
            adi_pb: None,
        }
    }
}

impl AnisetteState {
    pub fn new() -> AnisetteState {
        AnisetteState::default()
    }

    pub fn is_provisioned(&self) -> bool {
        self.adi_pb.is_some()
    }

    fn md_lu(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(&self.keychain_identifier);
        hasher.finalize().into()
    }

    fn device_id(&self) -> String {
        Uuid::from_bytes(self.keychain_identifier).to_string()
    }
}

pub struct AnisetteClient {
    client_info: AnisetteClientInfo,
    url: String,
    http_client: Client,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct ProvisionBodyData {
    header: Dictionary,
    request: Dictionary,
}

#[derive(Debug)]
pub struct AnisetteData {
    machine_id: String,
    one_time_password: String,
    routing_info: String,
    device_description: String,
    local_user_id: String,
    device_unique_identifier: String,
}

impl AnisetteData {
    pub fn get_headers(&self, serial: String) -> HashMap<String, String> {
        let dt: DateTime<Utc> = Utc::now().round_subsecs(0);

        HashMap::from_iter(
            [
                (
                    "X-Apple-I-Client-Time".to_string(),
                    dt.format("%+").to_string().replace("+00:00", "Z"),
                ),
                ("X-Apple-I-SRL-NO".to_string(), serial),
                ("X-Apple-I-TimeZone".to_string(), "UTC".to_string()),
                ("X-Apple-Locale".to_string(), "en_US".to_string()),
                ("X-Apple-I-MD-RINFO".to_string(), self.routing_info.clone()),
                ("X-Apple-I-MD-LU".to_string(), self.local_user_id.clone()),
                (
                    "X-Mme-Device-Id".to_string(),
                    self.device_unique_identifier.clone(),
                ),
                ("X-Apple-I-MD".to_string(), self.one_time_password.clone()),
                ("X-Apple-I-MD-M".to_string(), self.machine_id.clone()),
                (
                    "X-Mme-Client-Info".to_string(),
                    self.device_description.clone(),
                ),
            ]
            .into_iter(),
        )
    }
}

fn validate_remote_url(url: &str) -> Result<(), AnisetteError> {
    if url.starts_with("https://") && url.len() > "https://".len() {
        Ok(())
    } else {
        Err(AnisetteError::InvalidArgument(format!(
            "remote anisette URL must use https: {url}"
        )))
    }
}

fn make_reqwest() -> Result<Client, AnisetteError> {
    Ok(ClientBuilder::new()
        .http1_title_case_headers()
        .danger_accept_invalid_certs(true) // TODO: pin the apple certificate
        .connect_timeout(REMOTE_CONNECT_TIMEOUT)
        .timeout(REMOTE_REQUEST_TIMEOUT)
        .build()?)
}

fn make_remote_reqwest() -> Result<Client, AnisetteError> {
    Ok(ClientBuilder::new()
        .http1_title_case_headers()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(REMOTE_CONNECT_TIMEOUT)
        .timeout(REMOTE_REQUEST_TIMEOUT)
        .build()?)
}

const PROVISION_HTTP_ATTEMPTS: usize = 5;

async fn send_with_retry<F>(mut make_request: F) -> Result<reqwest::Response, AnisetteError>
where
    F: FnMut() -> Result<RequestBuilder, AnisetteError>,
{
    for attempt in 1..=PROVISION_HTTP_ATTEMPTS {
        let response = make_request()?.send().await?;
        let status = response.status();
        if matches!(status.as_u16(), 502 | 503 | 504 | 429) && attempt < PROVISION_HTTP_ATTEMPTS {
            let delay = attempt as u64;
            debug!(
                "GSA returned HTTP {status}; retrying in {delay}s ({attempt}/{PROVISION_HTTP_ATTEMPTS})"
            );
            tokio::time::sleep(Duration::from_secs(delay)).await;
            continue;
        }
        return Ok(response);
    }
    unreachable!("retry loop always returns on the last attempt")
}

impl AnisetteClient {
    pub async fn new(url: String) -> Result<AnisetteClient, AnisetteError> {
        let url = url.trim_end_matches('/').to_string();
        validate_remote_url(&url)?;
        let http_client = make_remote_reqwest()?;
        let path = format!("{url}/v3/client_info");
        let response = http_client.get(path).send().await?;
        if response.status().is_redirection() {
            return Err(AnisetteError::InvalidResponse(format!(
                "remote anisette server returned redirect: {}",
                response.status()
            )));
        }
        let client_info = response
            .error_for_status()?
            .json::<AnisetteClientInfo>()
            .await?;
        Ok(AnisetteClient {
            client_info,
            url,
            http_client,
        })
    }

    fn build_apple_request(
        &self,
        state: &AnisetteState,
        builder: RequestBuilder,
        client_info: &str,
    ) -> RequestBuilder {
        let dt: DateTime<Utc> = Utc::now().round_subsecs(0);

        builder
            .header("X-Mme-Client-Info", client_info)
            .header("User-Agent", &self.client_info.user_agent)
            .header("Content-Type", "text/x-xml-plist")
            .header("X-Apple-I-MD-LU", encode_hex(&state.md_lu()))
            .header("X-Mme-Device-Id", state.device_id())
            .header("X-Apple-I-Client-Time", dt.format("%+").to_string())
            .header("X-Apple-I-TimeZone", "UTC")
            .header("X-Apple-Locale", "en_US")
    }

    pub async fn get_headers(&self, state: &AnisetteState) -> Result<AnisetteData, AnisetteError> {
        let path = format!("{}/v3/get_headers", self.url);

        #[derive(Serialize)]
        struct GetHeadersBody {
            identifier: String,
            adi_pb: String,
        }
        let body = GetHeadersBody {
            identifier: base64_encode(&state.keychain_identifier),
            adi_pb: base64_encode(
                state
                    .adi_pb
                    .as_ref()
                    .ok_or(AnisetteError::AnisetteNotProvisioned)?,
            ),
        };

        let response = self.http_client.post(path).json(&body).send().await?;
        if response.status().is_redirection() {
            return Err(AnisetteError::InvalidResponse(format!(
                "remote anisette server returned redirect: {}",
                response.status()
            )));
        }
        let body = response.text().await?;
        parse_headers_response(&body, &self.client_info.client_info, state)
    }

    pub async fn provision(&self, state: &mut AnisetteState) -> Result<(), AnisetteError> {
        debug!("Provisioning Anisette");
        let http_client = make_reqwest()?;
        let resp = send_with_retry(|| {
            Ok(self.build_apple_request(
                &state,
                http_client.get("https://gsa.apple.com/grandslam/GsService2/lookup"),
                LOOKUP_CLIENT_INFO,
            ))
        })
        .await?;
        let status = resp.status();
        let text = resp.text().await?;
        debug!("GSA lookup returned HTTP {status}: {}", body_snippet(&text));

        let protocol_val = plist::Value::from_reader(Cursor::new(text.as_str())).map_err(|err| {
            AnisetteError::InvalidResponse(format!(
                "lookup response from GSA (HTTP {status}) is not a plist ({err}): {}",
                body_snippet(&text)
            ))
        })?;
        let urls = protocol_val
            .as_dictionary()
            .and_then(|dict| dict.get("urls"))
            .and_then(|value| value.as_dictionary())
            .ok_or_else(|| {
                AnisetteError::InvalidResponse(format!(
                    "lookup response missing urls (HTTP {status}): {}",
                    body_snippet(&text)
                ))
            })?;

        let start_provisioning_url = urls
            .get("midStartProvisioning")
            .and_then(|value| value.as_string())
            .ok_or_else(|| {
                AnisetteError::InvalidResponse(format!(
                    "lookup response missing midStartProvisioning: {}",
                    body_snippet(&text)
                ))
            })?;
        let end_provisioning_url = urls
            .get("midFinishProvisioning")
            .and_then(|value| value.as_string())
            .ok_or_else(|| {
                AnisetteError::InvalidResponse(format!(
                    "lookup response missing midFinishProvisioning: {}",
                    body_snippet(&text)
                ))
            })?;
        debug!(
            "Got provisioning urls: {} and {}",
            start_provisioning_url, end_provisioning_url
        );

        let provision_ws_url = self
            .url
            .strip_prefix("https://")
            .map(|rest| format!("wss://{rest}/v3/provisioning_session"))
            .ok_or_else(|| {
                AnisetteError::InvalidArgument(format!(
                    "remote anisette URL must use https: {}",
                    self.url
                ))
            })?;
        let (mut connection, _) = connect_async(&provision_ws_url).await?;

        #[derive(Deserialize)]
        #[serde(tag = "result")]
        enum ProvisionInput {
            GiveIdentifier,
            GiveStartProvisioningData,
            GiveEndProvisioningData { cpim: String },
            ProvisioningSuccess { adi_pb: String },
        }

        let mut provisioned = false;
        loop {
            let data = match connection.next().await {
                Some(Ok(data)) => data,
                Some(Err(err)) => return Err(AnisetteError::WsError(err)),
                None => {
                    return Err(AnisetteError::InvalidResponse(
                        "provisioning connection closed before completion".to_string(),
                    ));
                }
            };
            if data.is_close() {
                return Err(AnisetteError::InvalidResponse(
                    "provisioning connection closed before completion".to_string(),
                ));
            }
            if !data.is_text() {
                continue;
            }
            let txt = data.to_text().map_err(|err| {
                AnisetteError::InvalidResponse(format!("invalid provisioning message: {err}"))
            })?;
            let msg: ProvisionInput = serde_json::from_str(txt)?;
            match msg {
                ProvisionInput::GiveIdentifier => {
                    #[derive(Serialize)]
                    struct Identifier {
                        identifier: String, // base64
                    }
                    let identifier = Identifier {
                        identifier: base64_encode(&state.keychain_identifier),
                    };
                    connection
                        .send(Message::Text(serde_json::to_string(&identifier)?.into()))
                        .await?;
                }
                ProvisionInput::GiveStartProvisioningData => {
                    let body_data = ProvisionBodyData {
                        header: Dictionary::new(),
                        request: Dictionary::new(),
                    };
                    let body = plist_to_string(&body_data)?;
                    let resp = send_with_retry(|| {
                        let http_client = make_reqwest()?;
                        Ok(self
                            .build_apple_request(
                                state,
                                http_client.post(start_provisioning_url),
                                &self.client_info.client_info,
                            )
                            .body(body.clone()))
                    })
                    .await?;
                    let status = resp.status();
                    let text = resp.text().await?;
                    debug!(
                        "Start provisioning returned HTTP {status}: {}",
                        body_snippet(&text)
                    );

                    let protocol_val =
                        plist::Value::from_reader(Cursor::new(text.as_str())).map_err(|err| {
                            AnisetteError::InvalidResponse(format!(
                                "start provisioning response (HTTP {status}) is not a plist ({err}): {}",
                                body_snippet(&text)
                            ))
                        })?;
                    let spim = protocol_val
                        .as_dictionary()
                        .and_then(|dict| dict.get("Response"))
                        .and_then(|value| value.as_dictionary())
                        .and_then(|dict| dict.get("spim"))
                        .and_then(|value| value.as_string())
                        .ok_or_else(|| {
                            AnisetteError::InvalidResponse(format!(
                                "start provisioning response missing spim (HTTP {status}): {}",
                                body_snippet(&text)
                            ))
                        })?;

                    debug!("GiveStartProvisioningData");
                    #[derive(Serialize)]
                    struct Spim {
                        spim: String, // base64
                    }
                    let spim = Spim {
                        spim: spim.to_string(),
                    };
                    connection
                        .send(Message::Text(serde_json::to_string(&spim)?.into()))
                        .await?;
                }
                ProvisionInput::GiveEndProvisioningData { cpim } => {
                    let body_data = ProvisionBodyData {
                        header: Dictionary::new(),
                        request: Dictionary::from_iter([("cpim", cpim)].into_iter()),
                    };
                    let body = plist_to_string(&body_data)?;
                    let resp = send_with_retry(|| {
                        let http_client = make_reqwest()?;
                        Ok(self
                            .build_apple_request(
                                state,
                                http_client.post(end_provisioning_url),
                                &self.client_info.client_info,
                            )
                            .body(body.clone()))
                    })
                    .await?;
                    let status = resp.status();
                    let text = resp.text().await?;
                    debug!(
                        "End provisioning returned HTTP {status}: {}",
                        body_snippet(&text)
                    );

                    let protocol_val =
                        plist::Value::from_reader(Cursor::new(text.as_str())).map_err(|err| {
                            AnisetteError::InvalidResponse(format!(
                                "end provisioning response (HTTP {status}) is not a plist ({err}): {}",
                                body_snippet(&text)
                            ))
                        })?;
                    let response = protocol_val
                        .as_dictionary()
                        .and_then(|dict| dict.get("Response"))
                        .and_then(|value| value.as_dictionary())
                        .ok_or_else(|| {
                            AnisetteError::InvalidResponse(format!(
                                "end provisioning response missing Response (HTTP {status}): {}",
                                body_snippet(&text)
                            ))
                        })?;

                    debug!("GiveEndProvisioningData");

                    #[derive(Serialize)]
                    struct EndProvisioning<'t> {
                        ptm: &'t str,
                        tk: &'t str,
                    }
                    let ptm = response
                        .get("ptm")
                        .and_then(|value| value.as_string())
                        .ok_or_else(|| {
                            AnisetteError::InvalidResponse(format!(
                                "end provisioning response missing ptm: {}",
                                body_snippet(&text)
                            ))
                        })?;
                    let tk = response
                        .get("tk")
                        .and_then(|value| value.as_string())
                        .ok_or_else(|| {
                            AnisetteError::InvalidResponse(format!(
                                "end provisioning response missing tk: {}",
                                body_snippet(&text)
                            ))
                        })?;
                    let end_provisioning = EndProvisioning { ptm, tk };
                    connection
                        .send(Message::Text(
                            serde_json::to_string(&end_provisioning)?.into(),
                        ))
                        .await?;
                }
                ProvisionInput::ProvisioningSuccess { adi_pb } => {
                    debug!("ProvisioningSuccess");
                    state.adi_pb = Some(base64_decode(&adi_pb)?);
                    provisioned = true;
                    let _ = connection.close(None).await;
                    break;
                }
            }
        }

        if !provisioned {
            return Err(AnisetteError::InvalidResponse(
                "provisioning did not complete".to_string(),
            ));
        }

        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "result")]
enum AnisetteHeadersResponse {
    GetHeadersError {
        message: String,
    },
    Headers {
        #[serde(rename = "X-Apple-I-MD-M")]
        machine_id: String,
        #[serde(rename = "X-Apple-I-MD")]
        one_time_password: String,
        #[serde(rename = "X-Apple-I-MD-RINFO")]
        routing_info: String,
    },
}

fn parse_headers_response(
    body: &str,
    client_info: &str,
    state: &AnisetteState,
) -> Result<AnisetteData, AnisetteError> {
    let headers: AnisetteHeadersResponse = serde_json::from_str(body).map_err(|err| {
        debug!(
            "Unexpected get_headers response: {}",
            body_snippet(body)
        );
        AnisetteError::SerdeError(err)
    })?;
    match headers {
        AnisetteHeadersResponse::GetHeadersError { message } => {
            if message.contains("-45061") {
                Err(AnisetteError::AnisetteNotProvisioned)
            } else {
                Err(AnisetteError::RemoteError(message))
            }
        }
        AnisetteHeadersResponse::Headers {
            machine_id,
            one_time_password,
            routing_info,
        } => Ok(AnisetteData {
            machine_id,
            one_time_password,
            routing_info,
            device_description: client_info.to_string(),
            local_user_id: encode_hex(&state.md_lu()),
            device_unique_identifier: state.device_id(),
        }),
    }
}

pub struct RemoteAnisetteProviderV3 {
    client_url: String,
    client: Option<AnisetteClient>,
    pub state: Option<AnisetteState>,
    state_path: PathBuf,
    serial: String,
}

impl RemoteAnisetteProviderV3 {
    pub fn new(
        url: String,
        configuration_path: PathBuf,
        serial: String,
    ) -> RemoteAnisetteProviderV3 {
        Self::with_state_path(url, configuration_path.join("state.plist"), serial)
    }

    pub fn with_state_path(
        url: String,
        state_path: PathBuf,
        serial: String,
    ) -> RemoteAnisetteProviderV3 {
        RemoteAnisetteProviderV3 {
            client_url: url,
            client: None,
            state: None,
            state_path,
            serial,
        }
    }

    pub fn for_server(
        server: AnisetteServer,
        configuration_path: PathBuf,
        serial: String,
    ) -> RemoteAnisetteProviderV3 {
        Self::with_state_path(
            server.url().to_string(),
            server.state_path(&configuration_path),
            serial,
        )
    }
}

#[async_trait]
impl AnisetteHeadersProvider for RemoteAnisetteProviderV3 {
    async fn get_anisette_headers(
        &mut self,
        _skip_provisioning: bool,
    ) -> Result<HashMap<String, String>, AnisetteError> {
        if self.client.is_none() {
            let client = AnisetteClient::new(self.client_url.clone()).await?;
            self.client = Some(client);
        }
        let client = self.client.as_ref().ok_or(AnisetteError::Misc)?;

        let state_path = self.state_path.clone();
        if let Some(parent) = state_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        if self.state.is_none() {
            let loaded: Result<AnisetteState, plist::Error> = plist::from_file(&state_path);
            self.state = Some(match loaded {
                Ok(state) => state,
                Err(error) => {
                    debug!(
                        "Failed to load anisette state from {}: {}",
                        state_path.display(),
                        error
                    );
                    AnisetteState::new()
                }
            });
        }

        let state = self.state.as_mut().ok_or(AnisetteError::Misc)?;
        if !state.is_provisioned() {
            client.provision(state).await?;
            plist::to_file_xml(&state_path, state)?;
        }
        let data = match client.get_headers(state).await {
            Ok(data) => data,
            Err(err) => {
                if matches!(err, AnisetteError::AnisetteNotProvisioned) {
                    state.adi_pb = None;
                    client.provision(state).await?;
                    plist::to_file_xml(&state_path, state)?;
                    client.get_headers(state).await?
                } else {
                    return Err(err);
                }
            }
        };
        Ok(data.get_headers(self.serial.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AnisetteState, RemoteAnisetteProviderV3, base64_decode, parse_headers_response,
        validate_remote_url,
    };
    use crate::anisette_headers_provider::AnisetteHeadersProvider;
    use crate::{AnisetteError, AnisetteServer, DEFAULT_ANISETTE_URL_V3};
    use log::info;
    use std::path::PathBuf;

    #[ignore = "requires network access"]
    #[tokio::test]
    async fn fetch_anisette_remote_v3() -> Result<(), AnisetteError> {
        crate::tests::init_logger();

        let mut provider = RemoteAnisetteProviderV3::new(
            DEFAULT_ANISETTE_URL_V3.to_string(),
            "anisette_test".into(),
            "0".to_string(),
        );
        info!(
            "Remote headers: {:?}",
            (&mut provider as &mut dyn AnisetteHeadersProvider)
                .get_authentication_headers()
                .await?
        );
        Ok(())
    }

    #[test]
    fn remote_url_validation_requires_https() {
        assert!(validate_remote_url("https://ani3.stikstore.app").is_ok());
        assert!(matches!(
            validate_remote_url("http://ani3.stikstore.app"),
            Err(AnisetteError::InvalidArgument(_))
        ));
        assert!(matches!(
            validate_remote_url("https://"),
            Err(AnisetteError::InvalidArgument(_))
        ));
    }

    #[test]
    fn provider_for_server_uses_selected_url_and_isolated_state() {
        let base = PathBuf::from("anisette-state-base");
        let stikstore = RemoteAnisetteProviderV3::for_server(
            AnisetteServer::Stikstore,
            base.clone(),
            "0".into(),
        );
        let auto =
            RemoteAnisetteProviderV3::for_server(AnisetteServer::Auto, base.clone(), "0".into());
        let mac = RemoteAnisetteProviderV3::for_server(
            AnisetteServer::JkcoxsonMac,
            base.clone(),
            "0".into(),
        );
        let sidestore = RemoteAnisetteProviderV3::for_server(
            AnisetteServer::SideStore,
            base.clone(),
            "0".into(),
        );
        let jkcoxson = RemoteAnisetteProviderV3::for_server(
            AnisetteServer::Jkcoxson,
            base.clone(),
            "0".into(),
        );

        assert_eq!(stikstore.client_url, "https://ani3.stikstore.app");
        assert_eq!(auto.client_url, stikstore.client_url);
        assert_eq!(auto.state_path, stikstore.state_path);
        assert_eq!(mac.client_url, "https://mac-ani.jkcoxson.com");
        assert_eq!(mac.state_path, base.join("state.plist"));
        assert_eq!(sidestore.client_url, "https://new.ani.sidestore.io");
        assert_eq!(jkcoxson.client_url, "https://ani.jkcoxson.com");

        assert_ne!(sidestore.state_path, stikstore.state_path);
        assert_ne!(jkcoxson.state_path, stikstore.state_path);
        assert_ne!(sidestore.state_path, jkcoxson.state_path);
        assert_ne!(mac.state_path, stikstore.state_path);
    }

    #[test]
    fn header_response_errors_are_propagated() {
        let state = AnisetteState::new();

        let error = parse_headers_response("not json", "client", &state)
            .expect_err("invalid JSON must fail");
        assert!(matches!(error, AnisetteError::SerdeError(_)));

        let error = parse_headers_response(
            r#"{"result":"GetHeadersError","message":"server says no"}"#,
            "client",
            &state,
        )
        .expect_err("remote error must be propagated");
        assert!(matches!(
            error,
            AnisetteError::RemoteError(message) if message == "server says no"
        ));

        let error = parse_headers_response(
            r#"{"result":"GetHeadersError","message":"error -45061"}"#,
            "client",
            &state,
        )
        .expect_err("not provisioned error must be mapped");
        assert!(matches!(error, AnisetteError::AnisetteNotProvisioned));

        let data = parse_headers_response(
            r#"{"result":"Headers","X-Apple-I-MD-M":"mid","X-Apple-I-MD":"otp","X-Apple-I-MD-RINFO":"17106176"}"#,
            "client-info",
            &state,
        )
        .expect("valid headers response");
        let headers = data.get_headers("0".to_string());
        assert_eq!(
            headers.get("X-Apple-I-MD-M").map(String::as_str),
            Some("mid")
        );
        assert_eq!(
            headers.get("X-Mme-Client-Info").map(String::as_str),
            Some("client-info")
        );
    }

    #[test]
    fn invalid_base64_is_an_error() {
        assert!(matches!(
            base64_decode("not base64!"),
            Err(AnisetteError::InvalidResponse(_))
        ));
    }

    #[test]
    fn malformed_state_plist_returns_error() {
        let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>keychain_identifier</key>
    <data>AQID</data>
</dict>
</plist>"#;
        let result: Result<AnisetteState, plist::Error> = plist::from_bytes(plist.as_bytes());
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn insecure_url_fails_before_network() {
        let mut provider = RemoteAnisetteProviderV3::new(
            "http://127.0.0.1:9".to_string(),
            PathBuf::from("unused-anisette-state"),
            "0".to_string(),
        );
        let error = provider
            .get_anisette_headers(false)
            .await
            .expect_err("http anisette URL must be rejected");
        assert!(matches!(error, AnisetteError::InvalidArgument(_)));
    }
}
