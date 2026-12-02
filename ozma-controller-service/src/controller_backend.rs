//! Fixed HTTP bridge from admitted service RPCs to a local Ozma controller.

use std::{
    collections::{HashMap, VecDeque},
    fmt,
    net::IpAddr,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use reqwest::{header::HeaderValue, Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use crate::{
    adapter_handshake::{AdapterHandshakeError, AdmittedServiceChannel},
    adapter_runtime::AdapterChannelHandler,
    dispatch::{dispatch_service_rpc, ServiceRpcBackend, ServiceRpcBackendError},
    service_rpc::{
        ServiceRpcControllerSummary, ServiceRpcNodeSummary, ServiceRpcRequest,
        MAX_SERVICE_RPC_NODE_SUMMARIES, MAX_SERVICE_RPC_REQUEST_BYTES,
    },
};

const CONTROLLER_REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_CONTROLLER_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_AUTH_RESPONSE_BYTES: usize = 8 * 1024;
const LOGIN_WINDOW: Duration = Duration::from_secs(60);
const LOGIN_ATTEMPTS_PER_USER: usize = 5;
const MAX_RATE_LIMITED_USERS: usize = 2048;

#[derive(Debug)]
pub enum ControllerBackendConfigError {
    InvalidUrl,
    HttpClient,
}

impl fmt::Display for ControllerBackendConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidUrl => "controller API must be configured on a loopback address",
            Self::HttpClient => "controller API HTTP client could not be initialized",
        })
    }
}

impl std::error::Error for ControllerBackendConfigError {}

#[derive(Clone, Default)]
pub struct ControllerLoginRateLimiter {
    attempts: Arc<StdMutex<HashMap<String, VecDeque<Instant>>>>,
}

impl ControllerLoginRateLimiter {
    fn record(&self, username: &str) -> Result<(), ServiceRpcBackendError> {
        let now = Instant::now();
        let key = username.to_lowercase();
        let mut attempts = self
            .attempts
            .lock()
            .map_err(|_| ServiceRpcBackendError::Unavailable)?;
        attempts.retain(|_, times| {
            while times
                .front()
                .is_some_and(|time| now.duration_since(*time) >= LOGIN_WINDOW)
            {
                times.pop_front();
            }
            !times.is_empty()
        });
        if !attempts.contains_key(&key) && attempts.len() >= MAX_RATE_LIMITED_USERS {
            return Err(ServiceRpcBackendError::RateLimited);
        }
        let user_attempts = attempts.entry(key).or_default();
        if user_attempts.len() >= LOGIN_ATTEMPTS_PER_USER {
            return Err(ServiceRpcBackendError::RateLimited);
        }
        user_attempts.push_back(now);
        Ok(())
    }
}

#[derive(Clone)]
pub struct ControllerApiHandler {
    base_url: Url,
    client: Client,
    login_rate_limiter: ControllerLoginRateLimiter,
}

impl ControllerApiHandler {
    /// Only a loopback controller API is accepted. Controller credentials
    /// never go to a user-supplied or Connect-supplied destination.
    pub fn new(base_url: &str) -> Result<Self, ControllerBackendConfigError> {
        let mut base_url =
            Url::parse(base_url).map_err(|_| ControllerBackendConfigError::InvalidUrl)?;
        if !matches!(base_url.scheme(), "http" | "https")
            || !base_url.username().is_empty()
            || base_url.password().is_some()
            || base_url.query().is_some()
            || base_url.fragment().is_some()
            || !matches!(base_url.path(), "" | "/")
            || !base_url
                .host_str()
                .and_then(|host| host.parse::<IpAddr>().ok())
                .is_some_and(|ip| ip.is_loopback())
        {
            return Err(ControllerBackendConfigError::InvalidUrl);
        }
        base_url.set_path("/");
        let client = Client::builder()
            .timeout(CONTROLLER_REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ControllerBackendConfigError::HttpClient)?;
        Ok(Self {
            base_url,
            client,
            login_rate_limiter: ControllerLoginRateLimiter::default(),
        })
    }

    fn backend(&self) -> ControllerApiBackend {
        ControllerApiBackend {
            base_url: self.base_url.clone(),
            client: self.client.clone(),
            login_rate_limiter: self.login_rate_limiter.clone(),
            auth: Mutex::new(ControllerAuthState::default()),
        }
    }
}

#[async_trait]
impl AdapterChannelHandler for ControllerApiHandler {
    async fn serve(
        &self,
        channel: &mut AdmittedServiceChannel,
    ) -> Result<(), AdapterHandshakeError> {
        let backend = self.backend();
        loop {
            let plaintext = Zeroizing::new(channel.receive().await?);
            if plaintext.len() > MAX_SERVICE_RPC_REQUEST_BYTES {
                return Err(AdapterHandshakeError::InvalidMessage);
            }
            let request = ServiceRpcRequest::from_frame(&plaintext)
                .map_err(|_| AdapterHandshakeError::InvalidMessage)?;
            let reply = dispatch_service_rpc(&request, &backend).await;
            let response = reply
                .to_frame(&request)
                .map_err(|_| AdapterHandshakeError::InvalidMessage)?;
            channel.send(&response).await?;
        }
    }
}

#[derive(Default)]
struct ControllerAuthState {
    token: Option<Zeroizing<String>>,
    expires_at: Option<Instant>,
    login_succeeded: bool,
    login_in_progress: bool,
}

struct ControllerApiBackend {
    base_url: Url,
    client: Client,
    login_rate_limiter: ControllerLoginRateLimiter,
    auth: Mutex<ControllerAuthState>,
}

#[derive(Serialize)]
struct ControllerLoginRequest<'a> {
    username: &'a str,
    password: &'a str,
}

#[derive(Deserialize)]
struct ControllerLoginResponse {
    token: Zeroizing<String>,
    expires_in: u64,
}

#[derive(Serialize)]
struct ControllerRemoteControlRequest<'a> {
    operation: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(tag = "operation", deny_unknown_fields)]
enum ControllerRemoteControlResponse {
    #[serde(rename = "controller.summary")]
    ControllerSummary {
        contract_version: u8,
        result: ServiceRpcControllerSummary,
    },
    #[serde(rename = "nodes.list")]
    NodesList {
        contract_version: u8,
        result: Vec<ServiceRpcNodeSummary>,
        active_node_id: Option<String>,
    },
    #[serde(rename = "nodes.get_status")]
    NodeStatus {
        contract_version: u8,
        result: ServiceRpcNodeSummary,
    },
}

#[async_trait]
impl ServiceRpcBackend for ControllerApiBackend {
    async fn auth_login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(), ServiceRpcBackendError> {
        {
            let mut state = self.auth.lock().await;
            if state.login_succeeded || state.login_in_progress {
                return Err(ServiceRpcBackendError::Forbidden);
            }
            self.login_rate_limiter.record(username)?;
            state.login_in_progress = true;
        }

        let result = self.request_login(username, password).await;
        let mut state = self.auth.lock().await;
        state.login_in_progress = false;
        match result {
            Ok((token, expires_in)) => {
                if state.login_succeeded
                    || token.is_empty()
                    || token.len() > 8192
                    || expires_in == 0
                {
                    return Err(ServiceRpcBackendError::Internal);
                }
                state.token = Some(token);
                state.expires_at =
                    Some(Instant::now() + Duration::from_secs(expires_in.min(31 * 24 * 60 * 60)));
                state.login_succeeded = true;
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    async fn controller_summary(
        &self,
    ) -> Result<ServiceRpcControllerSummary, ServiceRpcBackendError> {
        match self
            .request_remote_control("controller.summary", None)
            .await?
        {
            ControllerRemoteControlResponse::ControllerSummary {
                contract_version: 1,
                result,
            } => Ok(result),
            _ => Err(ServiceRpcBackendError::Internal),
        }
    }

    async fn nodes_list(
        &self,
        limit: usize,
    ) -> Result<(Vec<ServiceRpcNodeSummary>, Option<String>), ServiceRpcBackendError> {
        let response = self.request_remote_control("nodes.list", None).await?;
        match response {
            ControllerRemoteControlResponse::NodesList {
                contract_version: 1,
                result,
                active_node_id,
            } if result.len() <= limit && result.len() <= MAX_SERVICE_RPC_NODE_SUMMARIES => {
                Ok((result, active_node_id))
            }
            _ => Err(ServiceRpcBackendError::Internal),
        }
    }

    async fn node_get_status(
        &self,
        node_id: &str,
    ) -> Result<ServiceRpcNodeSummary, ServiceRpcBackendError> {
        match self
            .request_remote_control("nodes.get_status", Some(node_id))
            .await?
        {
            ControllerRemoteControlResponse::NodeStatus {
                contract_version: 1,
                result,
            } => Ok(result),
            _ => Err(ServiceRpcBackendError::Internal),
        }
    }
}

impl ControllerApiBackend {
    async fn request_login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(Zeroizing<String>, u64), ServiceRpcBackendError> {
        let response = self
            .client
            .post(self.endpoint("/api/v1/auth/token")?)
            .json(&ControllerLoginRequest { username, password })
            .send()
            .await
            .map_err(|_| ServiceRpcBackendError::Unavailable)?;
        if !response.status().is_success() {
            return Err(map_controller_status(response.status(), true));
        }
        let response: ControllerLoginResponse =
            read_bounded_json(response, MAX_AUTH_RESPONSE_BYTES).await?;
        Ok((response.token, response.expires_in))
    }

    async fn request_remote_control(
        &self,
        operation: &str,
        node_id: Option<&str>,
    ) -> Result<ControllerRemoteControlResponse, ServiceRpcBackendError> {
        let mut state = self.auth.lock().await;
        let expired = state
            .expires_at
            .is_none_or(|expires_at| Instant::now() >= expires_at);
        if expired || state.token.is_none() {
            state.token = None;
            state.expires_at = None;
            return Err(ServiceRpcBackendError::Unauthenticated);
        }
        let bearer = Zeroizing::new(format!(
            "Bearer {}",
            state.token.as_ref().expect("checked above").as_str()
        ));
        drop(state);
        let mut authorization =
            HeaderValue::from_str(&bearer).map_err(|_| ServiceRpcBackendError::Internal)?;
        authorization.set_sensitive(true);

        let response = self
            .client
            .post(self.endpoint("/api/v1/remote-control")?)
            .header(reqwest::header::AUTHORIZATION, authorization)
            .json(&ControllerRemoteControlRequest { operation, node_id })
            .send()
            .await
            .map_err(|_| ServiceRpcBackendError::Unavailable)?;
        if !response.status().is_success() {
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED {
                let mut state = self.auth.lock().await;
                state.token = None;
                state.expires_at = None;
            }
            return Err(map_controller_status(status, false));
        }
        read_bounded_json(response, MAX_CONTROLLER_RESPONSE_BYTES).await
    }

    fn endpoint(&self, path: &str) -> Result<Url, ServiceRpcBackendError> {
        self.base_url
            .join(path.trim_start_matches('/'))
            .map_err(|_| ServiceRpcBackendError::Internal)
    }
}

async fn read_bounded_json<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
    maximum_bytes: usize,
) -> Result<T, ServiceRpcBackendError> {
    if response
        .content_length()
        .is_some_and(|length| length > maximum_bytes as u64)
    {
        return Err(ServiceRpcBackendError::Internal);
    }
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ServiceRpcBackendError::Unavailable)?
    {
        if body.len().saturating_add(chunk.len()) > maximum_bytes {
            return Err(ServiceRpcBackendError::Internal);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ServiceRpcBackendError::Internal)
}

fn map_controller_status(status: StatusCode, login: bool) -> ServiceRpcBackendError {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN if login => {
            ServiceRpcBackendError::Unauthenticated
        }
        StatusCode::UNAUTHORIZED => ServiceRpcBackendError::Unauthenticated,
        StatusCode::FORBIDDEN => ServiceRpcBackendError::Forbidden,
        StatusCode::NOT_FOUND => ServiceRpcBackendError::NotFound,
        StatusCode::TOO_MANY_REQUESTS => ServiceRpcBackendError::RateLimited,
        status if status.is_server_error() => ServiceRpcBackendError::Unavailable,
        _ => ServiceRpcBackendError::Internal,
    }
}
