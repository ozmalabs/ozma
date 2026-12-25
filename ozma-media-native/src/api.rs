// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Authenticated controller API client for the `/api/v1/media` routes.
//!
//! The bearer credential lives only in memory. Redirects are disabled and
//! environment proxies are ignored so credentials are sent only to the
//! configured controller origin. TLS verification always uses the platform /
//! webpki trust store and cannot be disabled through this client.

use crate::util::{truncate_for_display, Secret};
use reqwest::blocking::{Client, Response};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, RANGE, USER_AGENT,
};
use reqwest::redirect::Policy;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::{Duration, Instant};
use url::Url;

const USER_AGENT_VALUE: &str = "ozma-media-native/0.1";
const CONTENT_PREFIX: &str = "/api/v1/media/offers/";
const HLS_PREFIX: &str = "/api/v1/media/hls/";
const HLS_JOBS_PREFIX: &str = "/api/v1/media/hls-jobs/";
/// Cold HLS packaging can legitimately exceed 30s under host contention, so
/// the default async job wait covers a bounded transcode budget while staying
/// below the sustained qualification script's startup window.
pub const DEFAULT_HLS_JOB_TIMEOUT: Duration = Duration::from_secs(120);
const HLS_POLL_INITIAL_DELAY: Duration = Duration::from_millis(50);
const HLS_POLL_MAX_DELAY: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub enum ApiError {
    InvalidBaseUrl(String),
    SelectionMismatch(String),
    InvalidMediaUrl(String),
    Transport(String),
    Http { status: u16, detail: String },
    Decode(String),
    Unauthorized,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::InvalidBaseUrl(m) => write!(f, "invalid controller URL: {m}"),
            ApiError::SelectionMismatch(m) => write!(f, "controller selection mismatch: {m}"),
            ApiError::InvalidMediaUrl(m) => write!(f, "unsupported media URL: {m}"),
            ApiError::Transport(m) => write!(f, "controller request failed: {m}"),
            ApiError::Http { status, detail } => {
                if detail.is_empty() {
                    write!(f, "controller returned HTTP {status}")
                } else {
                    write!(f, "controller returned HTTP {status}: {detail}")
                }
            }
            ApiError::Decode(m) => write!(f, "controller response was not valid: {m}"),
            ApiError::Unauthorized => {
                write!(f, "controller rejected the credential (HTTP 401)")
            }
        }
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    pub fn status(&self) -> Option<u16> {
        match self {
            ApiError::Http { status, .. } => Some(*status),
            ApiError::Unauthorized => Some(401),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct ApiClient {
    base: Url,
    origin: String,
    client: Client,
    token: Option<Secret>,
}

impl fmt::Debug for ApiClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiClient")
            .field("origin", &self.origin)
            .field("token", &self.token)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MediaIdentity {
    #[serde(default)]
    pub work_id: String,
    #[serde(default)]
    pub edition_id: String,
    #[serde(default)]
    pub identity_namespace: Option<String>,
    #[serde(default)]
    pub identity_value: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CatalogItem {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub provider_item_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub media_type: String,
    #[serde(default)]
    pub release_year: Option<i64>,
    #[serde(default)]
    pub media_identity: Option<MediaIdentity>,
    #[serde(default)]
    pub source_revision: Option<String>,
    #[serde(default)]
    pub freshness: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ContinueWatchingPage {
    pub items: Vec<ContinueWatchingItem>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ContinueWatchingItem {
    pub work_id: String,
    pub edition_id: String,
    pub title: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    provider: String,
    media_type: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CatalogPage {
    #[serde(default)]
    pub items: Vec<CatalogItem>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub snapshot_revision: Option<u64>,
    #[serde(default)]
    pub principal_scope: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Offer {
    pub offer_id: String,
    #[serde(default)]
    pub work_id: String,
    #[serde(default)]
    pub edition_id: String,
    #[serde(default)]
    pub rendition_id: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub provider_item_id: String,
    #[serde(default)]
    pub principal_scope: String,
    #[serde(default)]
    pub source_revision: String,
    #[serde(default)]
    pub readiness: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub video_codec: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OfferSelection {
    pub offer: Offer,
    pub content_url: String,
    #[serde(default)]
    pub readiness: Option<String>,
    #[serde(default)]
    pub expected_wait_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AudioTrack {
    #[serde(default)]
    pub stream_index: i64,
    #[serde(default)]
    pub codec: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub channels: Option<u32>,
    #[serde(default)]
    pub channel_layout: Option<String>,
    #[serde(default)]
    pub default: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SubtitleTrack {
    #[serde(default)]
    pub stream_index: i64,
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub forced: Option<bool>,
    #[serde(default)]
    pub hearing_impaired: Option<bool>,
    #[serde(default)]
    pub hls_burn_in_supported: Option<bool>,
    #[serde(default)]
    pub hls_burn_in_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TracksResponse {
    #[serde(default)]
    pub offer_id: Option<String>,
    #[serde(default)]
    pub source_revision: Option<String>,
    #[serde(default)]
    pub container: Option<String>,
    #[serde(default)]
    pub video_codec: Option<String>,
    #[serde(default)]
    pub audio_tracks: Vec<AudioTrack>,
    #[serde(default)]
    pub subtitle_tracks: Vec<SubtitleTrack>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HlsVariant {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub playlist_url: String,
    #[serde(default)]
    pub segment_count: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HlsJob {
    #[serde(default)]
    pub job_id: String,
    #[serde(default)]
    pub status_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HlsSession {
    pub session_id: String,
    pub master_url: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub audio_stream_index: Option<i64>,
    #[serde(default)]
    pub audio_language: Option<String>,
    #[serde(default)]
    pub subtitle_stream_index: Option<i64>,
    #[serde(default)]
    pub subtitle_language: Option<String>,
    #[serde(default)]
    pub subtitle_kind: Option<String>,
    #[serde(default)]
    pub variants: Vec<HlsVariant>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProgressRecord {
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub watched: Option<bool>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub work_id: Option<String>,
    #[serde(default)]
    pub edition_id: Option<String>,
    #[serde(default)]
    pub principal_scope: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProgressResponse {
    #[serde(default)]
    pub progress: Option<ProgressRecord>,
    #[serde(default)]
    pub provider_progress: Option<ProgressRecord>,
}

#[derive(Debug, Deserialize)]
struct PlaybackOpenRaw {
    session_id: String,
    generation: u64,
    lease_token: String,
}

#[derive(Clone)]
pub struct PlaybackOpen {
    pub session_id: String,
    pub generation: u64,
    pub lease_token: Secret,
}

impl fmt::Debug for PlaybackOpen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlaybackOpen")
            .field("session_id", &self.session_id)
            .field("generation", &self.generation)
            .field("lease_token", &self.lease_token)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PlaybackEventResponse {
    #[serde(default)]
    pub state: serde_json::Value,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub sequence: u64,
}

impl PlaybackEventResponse {
    pub fn state_text(&self) -> String {
        match &self.state {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaybackOpenRequest<'a> {
    pub offer_id: &'a str,
    pub owner_id: &'a str,
    pub encoder_id: &'a str,
    pub destination_id: &'a str,
}

#[derive(Debug, Clone, Serialize)]
struct PlaybackEventRequest<'a> {
    session_id: &'a str,
    generation: u64,
    lease_token: &'a str,
    sequence: u64,
    event: &'a str,
    position_ms: u64,
}

impl ApiClient {
    pub fn new(base_url: &str, token: Option<Secret>) -> Result<Self, ApiError> {
        let mut base = Url::parse(base_url.trim())
            .map_err(|e| ApiError::InvalidBaseUrl(format!("cannot parse URL: {e}")))?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err(ApiError::InvalidBaseUrl(
                "only http and https controller URLs are supported".into(),
            ));
        }
        if base.scheme() == "http" {
            let loopback = match base.host() {
                Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => {
                    ip.is_loopback()
                        || ip.to_ipv4_mapped().map(|v4| v4.is_loopback()).unwrap_or(false)
                }
                None => false,
            };
            if !loopback {
                return Err(ApiError::InvalidBaseUrl(
                    "plaintext http is only allowed for loopback controller URLs; use https"
                        .into(),
                ));
            }
        }
        if base.username() != "" || base.password().is_some() {
            return Err(ApiError::InvalidBaseUrl(
                "controller URL must not embed credentials".into(),
            ));
        }
        if base.query().is_some() || base.fragment().is_some() {
            return Err(ApiError::InvalidBaseUrl(
                "controller URL must not contain a query or fragment".into(),
            ));
        }
        if base.path() != "/" && base.path() != "" {
            return Err(ApiError::InvalidBaseUrl(
                "controller URL must not contain a path prefix".into(),
            ));
        }
        base.set_path("");
        let origin = base.origin().ascii_serialization();
        if base.host_str().is_none() {
            return Err(ApiError::InvalidBaseUrl("controller URL has no host".into()));
        }
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .user_agent(USER_AGENT_VALUE)
            .http1_only()
            .build()
            .map_err(|e| ApiError::Transport(format!("cannot build HTTP client: {e}")))?;
        Ok(Self {
            base,
            origin,
            client,
            token,
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn has_token(&self) -> bool {
        self.token.as_ref().map(|t| !t.is_empty()).unwrap_or(false)
    }

    fn endpoint(&self, segments: &[&str], query: &[(&str, String)]) -> Result<Url, ApiError> {
        let mut url = self.base.clone();
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| ApiError::InvalidBaseUrl("base URL cannot hold a path".into()))?;
            path.clear();
            for segment in segments {
                path.push(segment);
            }
        }
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        Ok(url)
    }

    fn auth_headers(&self) -> Result<HeaderMap, ApiError> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        if let Some(token) = &self.token {
            let value = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
                .map_err(|_| ApiError::InvalidBaseUrl("credential contains invalid characters".into()))?;
            headers.insert(AUTHORIZATION, value);
        }
        Ok(headers)
    }

    fn request(
        &self,
        method: reqwest::Method,
        url: Url,
        body: Option<&serde_json::Value>,
    ) -> Result<Response, ApiError> {
        self.request_with_timeout(method, url, body, Duration::from_secs(60))
    }

    fn request_with_timeout(
        &self,
        method: reqwest::Method,
        url: Url,
        body: Option<&serde_json::Value>,
        timeout: Duration,
    ) -> Result<Response, ApiError> {
        self.request_with_timeout_headers(method, url, body, timeout, &[])
    }

    fn request_with_timeout_headers(
        &self,
        method: reqwest::Method,
        url: Url,
        body: Option<&serde_json::Value>,
        timeout: Duration,
        extra_headers: &[(&'static str, &'static str)],
    ) -> Result<Response, ApiError> {
        let mut headers = self.auth_headers()?;
        for (name, value) in extra_headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| ApiError::InvalidBaseUrl("invalid request header name".into()))?;
            let value = HeaderValue::from_str(value)
                .map_err(|_| ApiError::InvalidBaseUrl("invalid request header value".into()))?;
            headers.insert(name, value);
        }
        let mut builder = self
            .client
            .request(method, url)
            .headers(headers)
            .timeout(timeout.max(Duration::from_millis(1)));
        if let Some(body) = body {
            builder = builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(body).map_err(|e| ApiError::Decode(e.to_string()))?);
        }
        let response = builder.send().map_err(|e| {
            // reqwest errors do not include request headers, but strip any URL
            // query detail to keep diagnostics small and credential-free.
            let text = if e.is_timeout() {
                "request timed out".to_string()
            } else if e.is_connect() {
                "could not connect to controller".to_string()
            } else {
                truncate_for_display(&e.to_string(), 200)
            };
            ApiError::Transport(text)
        })?;
        Self::check_status(response)
    }

    fn check_status(response: Response) -> Result<Response, ApiError> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let code = status.as_u16();
        let body = response.text().unwrap_or_default();
        let detail = extract_detail(&body);
        if code == 401 {
            return Err(ApiError::Unauthorized);
        }
        Err(ApiError::Http { status: code, detail })
    }

    fn decode<T: DeserializeOwned>(response: Response) -> Result<T, ApiError> {
        let bytes = response.bytes().map_err(|e| ApiError::Transport(e.to_string()))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| ApiError::Decode(format!("unexpected JSON shape: {e}")))
    }

    fn get_json<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> Result<T, ApiError> {
        let url = self.endpoint(segments, query)?;
        let response = self.request(reqwest::Method::GET, url, None)?;
        Self::decode(response)
    }

    fn post_json<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        body: &serde_json::Value,
    ) -> Result<T, ApiError> {
        let url = self.endpoint(segments, &[])?;
        let response = self.request(reqwest::Method::POST, url, Some(body))?;
        Self::decode(response)
    }

    pub fn search_catalog(
        &self,
        query: &str,
        limit: u32,
        mode: &str,
        provider: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<CatalogPage, ApiError> {
        let mut params: Vec<(&str, String)> = vec![
            ("q", query.to_string()),
            ("limit", limit.to_string()),
            ("mode", mode.to_string()),
        ];
        if let Some(provider) = provider {
            params.push(("provider", provider.to_string()));
        }
        if let Some(cursor) = cursor {
            params.push(("cursor", cursor.to_string()));
        }
        self.get_json(&["api", "v1", "media", "catalog", "search"], &params)
    }

    pub fn browse_catalog(
        &self,
        limit: u32,
        provider: Option<&str>,
        media_type: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<CatalogPage, ApiError> {
        let mut params: Vec<(&str, String)> = vec![("limit", limit.to_string())];
        if let Some(provider) = provider {
            params.push(("provider", provider.to_string()));
        }
        if let Some(media_type) = media_type {
            params.push(("media_type", media_type.to_string()));
        }
        if let Some(cursor) = cursor {
            params.push(("cursor", cursor.to_string()));
        }
        self.get_json(&["api", "v1", "media", "catalog", "browse"], &params)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn select_offer(
        &self,
        work_id: &str,
        edition_id: Option<&str>,
        min_width: Option<u32>,
        min_height: Option<u32>,
        preferred_width: Option<u32>,
        preferred_height: Option<u32>,
    ) -> Result<OfferSelection, ApiError> {
        let mut params: Vec<(&str, String)> = vec![("work_id", work_id.to_string())];
        if let Some(edition_id) = edition_id {
            params.push(("edition_id", edition_id.to_string()));
        }
        if let Some(width) = min_width {
            params.push(("min_width", width.to_string()));
        }
        if let Some(height) = min_height {
            params.push(("min_height", height.to_string()));
        }
        if let Some(width) = preferred_width {
            params.push(("preferred_width", width.to_string()));
        }
        if let Some(height) = preferred_height {
            params.push(("preferred_height", height.to_string()));
        }
        self.get_json(&["api", "v1", "media", "offers", "select"], &params)
    }

    /// Select an offer for one exact edition and reject any response that
    /// names a different work or edition.
    pub fn select_offer_exact(
        &self,
        work_id: &str,
        edition_id: &str,
        min_width: Option<u32>,
        min_height: Option<u32>,
        preferred_width: Option<u32>,
        preferred_height: Option<u32>,
    ) -> Result<OfferSelection, ApiError> {
        if edition_id.trim().is_empty() {
            return Err(ApiError::SelectionMismatch(
                "an exact edition_id is required".into(),
            ));
        }
        let selection = self.select_offer(
            work_id,
            Some(edition_id),
            min_width,
            min_height,
            preferred_width,
            preferred_height,
        )?;
        if selection.offer.work_id != work_id {
            return Err(ApiError::SelectionMismatch(format!(
                "requested work_id '{work_id}', controller returned '{}'",
                selection.offer.work_id
            )));
        }
        if selection.offer.edition_id != edition_id {
            return Err(ApiError::SelectionMismatch(format!(
                "requested edition_id '{edition_id}', controller returned '{}'",
                selection.offer.edition_id
            )));
        }
        Ok(selection)
    }

    pub fn fetch_tracks(&self, offer_id: &str) -> Result<TracksResponse, ApiError> {
        self.get_json(
            &["api", "v1", "media", "offers", offer_id, "tracks"],
            &[],
        )
    }

    pub fn create_hls_session(
        &self,
        offer_id: &str,
        audio_stream_index: Option<i64>,
        subtitle_stream_index: Option<i64>,
    ) -> Result<HlsSession, ApiError> {
        self.create_hls_session_with_timeout(
            offer_id,
            audio_stream_index,
            subtitle_stream_index,
            DEFAULT_HLS_JOB_TIMEOUT,
        )
    }

    /// Create an HLS session, preferring asynchronous job admission. Legacy
    /// 200/201 responses return the session directly; 202 starts a bounded,
    /// same-origin status poll without ever submitting the job twice.
    pub fn create_hls_session_with_timeout(
        &self,
        offer_id: &str,
        audio_stream_index: Option<i64>,
        subtitle_stream_index: Option<i64>,
        deadline: Duration,
    ) -> Result<HlsSession, ApiError> {
        let mut body = serde_json::Map::new();
        if let Some(index) = audio_stream_index {
            body.insert("audio_stream_index".into(), serde_json::Value::from(index));
        }
        if let Some(index) = subtitle_stream_index {
            body.insert("subtitle_stream_index".into(), serde_json::Value::from(index));
        }
        let deadline = deadline.max(Duration::from_millis(1));
        let deadline_at = Instant::now() + deadline;
        let url = self.endpoint(&["api", "v1", "media", "offers", offer_id, "hls"], &[])?;
        let post_timeout = deadline_at
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        let response = self.request_with_timeout_headers(
            reqwest::Method::POST,
            url,
            Some(&serde_json::Value::Object(body)),
            post_timeout,
            &[("prefer", "respond-async")],
        )?;
        match response.status().as_u16() {
            200 | 201 => Self::decode(response),
            202 => {
                let job: HlsJob = Self::decode(response)?;
                self.poll_hls_job(job, deadline_at)
            }
            other => Err(ApiError::Decode(format!(
                "unexpected HLS session response status {other}"
            ))),
        }
    }

    fn poll_hls_job(&self, job: HlsJob, deadline_at: Instant) -> Result<HlsSession, ApiError> {
        let job_id = job.job_id.as_str();
        let valid_job_id = !job_id.is_empty()
            && job_id.len() <= 256
            && job_id.trim() == job_id
            && !job_id.contains('/')
            && !job_id.contains('\\')
            && !job_id.contains('?')
            && !job_id.contains('#')
            && !job_id.contains('%')
            && !job_id.contains("..")
            && !job_id
                .chars()
                .any(|c| c.is_control() || c.is_whitespace());
        if !valid_job_id {
            return Err(ApiError::Decode(
                "HLS job response has an invalid job_id".into(),
            ));
        }
        let expected_path = format!("{HLS_JOBS_PREFIX}{job_id}");
        let status_path_ok = if job.status_url.starts_with('/') {
            !job.status_url.starts_with("//") && job.status_url == expected_path
        } else {
            Url::parse(&job.status_url)
                .map(|parsed| {
                    parsed.origin().ascii_serialization() == self.origin
                        && parsed.username().is_empty()
                        && parsed.password().is_none()
                        && parsed.query().is_none()
                        && parsed.fragment().is_none()
                        && parsed.path() == expected_path
                })
                .unwrap_or(false)
        };
        if !status_path_ok {
            return Err(ApiError::InvalidMediaUrl(
                "HLS job status_url must be the exact same-origin controller path".into(),
            ));
        }
        // Rebuild the status URL from validated components on the configured
        // controller origin so credentials can never be forwarded elsewhere.
        let url = self.endpoint(
            &["api", "v1", "media", "hls-jobs", job_id],
            &[],
        )?;
        let mut delay = HLS_POLL_INITIAL_DELAY;
        loop {
            let now = Instant::now();
            if now >= deadline_at {
                return Err(ApiError::Transport(
                    "timed out waiting for HLS job".into(),
                ));
            }
            let remaining = deadline_at.saturating_duration_since(now);
            let response = self.request_with_timeout(
                reqwest::Method::GET,
                url.clone(),
                None,
                remaining.min(Duration::from_secs(30)).max(Duration::from_millis(1)),
            )?;
            match response.status().as_u16() {
                200 => return Self::decode(response),
                202 => {
                    let now = Instant::now();
                    if now >= deadline_at {
                        return Err(ApiError::Transport(
                            "timed out waiting for HLS job".into(),
                        ));
                    }
                    let sleep = delay.min(deadline_at.saturating_duration_since(now));
                    if !sleep.is_zero() {
                        std::thread::sleep(sleep);
                    }
                    delay = delay.saturating_mul(2).min(HLS_POLL_MAX_DELAY);
                }
                other => {
                    return Err(ApiError::Decode(format!(
                        "unexpected HLS job poll status {other}"
                    )));
                }
            }
        }
    }

    pub fn close_hls_session(&self, session_id: &str) -> Result<(), ApiError> {
        let url = self.endpoint(&["api", "v1", "media", "hls", session_id], &[])?;
        let _response = self.request(reqwest::Method::DELETE, url, None)?;
        Ok(())
    }

    pub(crate) fn continue_watching(&self) -> Result<ContinueWatchingPage, ApiError> {
        self.get_json(&["api", "v1", "media", "continue-watching"], &[])
    }

    pub fn fetch_progress(
        &self,
        work_id: &str,
        edition_id: &str,
        provider_item_id: Option<&str>,
    ) -> Result<ProgressResponse, ApiError> {
        let mut params: Vec<(&str, String)> = vec![
            ("work_id", work_id.to_string()),
            ("edition_id", edition_id.to_string()),
        ];
        if let Some(provider_item_id) = provider_item_id {
            params.push(("provider_item_id", provider_item_id.to_string()));
        }
        self.get_json(&["api", "v1", "media", "progress"], &params)
    }

    pub fn save_progress_direct(
        &self,
        offer_id: &str,
        position_ms: u64,
        duration_ms: u64,
    ) -> Result<ProgressRecord, ApiError> {
        let body = serde_json::json!({
            "offer_id": offer_id,
            "position_ms": position_ms,
            "duration_ms": duration_ms,
        });
        let response: serde_json::Value =
            self.post_json(&["api", "v1", "media", "progress"], &body)?;
        let record: ProgressResponse = serde_json::from_value(response)
            .map_err(|e| ApiError::Decode(format!("unexpected progress response: {e}")))?;
        record
            .progress
            .ok_or_else(|| ApiError::Decode("progress response omitted progress".into()))
    }

    pub fn save_progress_hls(
        &self,
        session_id: &str,
        position_ms: u64,
        duration_ms: u64,
    ) -> Result<ProgressRecord, ApiError> {
        let body = serde_json::json!({
            "session_id": session_id,
            "position_ms": position_ms,
            "duration_ms": duration_ms,
        });
        let response: serde_json::Value =
            self.post_json(&["api", "v1", "media", "progress"], &body)?;
        let record: ProgressResponse = serde_json::from_value(response)
            .map_err(|e| ApiError::Decode(format!("unexpected progress response: {e}")))?;
        record
            .progress
            .ok_or_else(|| ApiError::Decode("progress response omitted progress".into()))
    }

    pub fn open_playback(
        &self,
        offer_id: &str,
        owner_id: &str,
        encoder_id: &str,
        destination_id: &str,
    ) -> Result<PlaybackOpen, ApiError> {
        self.open_playback_with_timeout(
            offer_id,
            owner_id,
            encoder_id,
            destination_id,
            Duration::from_secs(60),
        )
    }

    pub fn open_playback_with_timeout(
        &self,
        offer_id: &str,
        owner_id: &str,
        encoder_id: &str,
        destination_id: &str,
        timeout: Duration,
    ) -> Result<PlaybackOpen, ApiError> {
        let body = serde_json::to_value(PlaybackOpenRequest {
            offer_id,
            owner_id,
            encoder_id,
            destination_id,
        })
        .map_err(|e| ApiError::Decode(e.to_string()))?;
        let url = self.endpoint(&["api", "v1", "media", "playback", "open"], &[])?;
        let response =
            self.request_with_timeout(reqwest::Method::POST, url, Some(&body), timeout)?;
        let raw: PlaybackOpenRaw = Self::decode(response)?;
        if raw.session_id.is_empty() || raw.lease_token.is_empty() || raw.generation == 0 {
            return Err(ApiError::Decode(
                "playback lease response is missing identity".into(),
            ));
        }
        Ok(PlaybackOpen {
            session_id: raw.session_id,
            generation: raw.generation,
            lease_token: Secret::new(raw.lease_token),
        })
    }

    /// Send one lease event. The token is serialized directly into the JSON
    /// body and never exposed in logs or errors.
    pub fn send_playback_event(
        &self,
        session_id: &str,
        generation: u64,
        lease_token: &Secret,
        sequence: u64,
        event: &str,
        position_ms: u64,
    ) -> Result<PlaybackEventResponse, ApiError> {
        self.send_playback_event_with_timeout(
            session_id,
            generation,
            lease_token,
            sequence,
            event,
            position_ms,
            Duration::from_secs(60),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_playback_event_with_timeout(
        &self,
        session_id: &str,
        generation: u64,
        lease_token: &Secret,
        sequence: u64,
        event: &str,
        position_ms: u64,
        timeout: Duration,
    ) -> Result<PlaybackEventResponse, ApiError> {
        let body = serde_json::to_value(PlaybackEventRequest {
            session_id,
            generation,
            lease_token: lease_token.expose(),
            sequence,
            event,
            position_ms,
        })
        .map_err(|e| ApiError::Decode(e.to_string()))?;
        let url = self.endpoint(&["api", "v1", "media", "playback", "event"], &[])?;
        let response =
            self.request_with_timeout(reqwest::Method::POST, url, Some(&body), timeout)?;
        Self::decode(response)
    }

    /// Convert a server-provided media URL (relative or on the configured
    /// controller origin) into a path that the local proxy may stream. Any
    /// other origin is refused so credentials are never forwarded elsewhere.
    pub fn media_path_only(&self, url: &str) -> Result<String, ApiError> {
        let trimmed = url.trim();
        if trimmed.is_empty()
            || trimmed.contains('\r')
            || trimmed.contains('\n')
            || trimmed.contains('\\')
            || trimmed.contains('#')
        {
            return Err(ApiError::InvalidMediaUrl(
                "media URL contains unsupported characters".into(),
            ));
        }
        let path_and_query = if trimmed.starts_with('/') {
            if trimmed.starts_with("//") {
                return Err(ApiError::InvalidMediaUrl(
                    "protocol-relative media URLs are not accepted".into(),
                ));
            }
            trimmed.to_string()
        } else {
            let parsed = Url::parse(trimmed)
                .map_err(|_| ApiError::InvalidMediaUrl("media URL is not valid".into()))?;
            if parsed.origin().ascii_serialization() != self.origin
                || parsed.username() != ""
                || parsed.password().is_some()
            {
                return Err(ApiError::InvalidMediaUrl(
                    "media URL points outside the configured controller origin".into(),
                ));
            }
            let mut value = parsed.path().to_string();
            if let Some(query) = parsed.query() {
                value.push('?');
                value.push_str(query);
            }
            value
        };
        let path_part = path_and_query.split('?').next().unwrap_or("");
        if !(path_part.starts_with(CONTENT_PREFIX) || path_part.starts_with(HLS_PREFIX)) {
            return Err(ApiError::InvalidMediaUrl(
                "media URL is outside the media delivery routes".into(),
            ));
        }
        if path_part.split('/').any(|seg| seg == ".." || seg == ".") || path_part.contains("//") {
            return Err(ApiError::InvalidMediaUrl(
                "media URL contains unsupported path segments".into(),
            ));
        }
        Ok(path_and_query)
    }

    /// Open a streaming GET against an authenticated media path. Only the
    /// configured controller origin is ever contacted and only Range /
    /// If-Range request headers are forwarded from local players.
    pub(crate) fn stream_media(
        &self,
        path_and_query: &str,
        range: Option<&str>,
        if_range: Option<&str>,
    ) -> Result<Response, ApiError> {
        let normalized = self.media_path_only(path_and_query)?;
        let target = format!("{}{}", self.origin, normalized);
        let url = Url::parse(&target)
            .map_err(|_| ApiError::InvalidMediaUrl("media URL is not valid".into()))?;
        if url.origin().ascii_serialization() != self.origin {
            return Err(ApiError::InvalidMediaUrl(
                "media URL points outside the configured controller origin".into(),
            ));
        }
        let mut headers = self.auth_headers()?;
        if let Some(range) = range {
            let value = HeaderValue::from_str(range)
                .map_err(|_| ApiError::InvalidMediaUrl("invalid Range header".into()))?;
            headers.insert(RANGE, value);
        }
        if let Some(if_range) = if_range {
            let value = HeaderValue::from_str(if_range)
                .map_err(|_| ApiError::InvalidMediaUrl("invalid If-Range header".into()))?;
            headers.insert(reqwest::header::IF_RANGE, value);
        }
        headers.remove(USER_AGENT);
        let response = self
            .client
            .get(url)
            .headers(headers)
            .timeout(Duration::from_secs(300))
            .send()
            .map_err(|e| {
                ApiError::Transport(format!("media stream request failed: {}", truncate_for_display(&e.to_string(), 160)))
            })?;
        Self::check_status(response)
    }
}

fn extract_detail(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(detail) = value.get("detail") {
            if let Some(text) = detail.as_str() {
                return truncate_for_display(text, 240);
            }
            if let Some(object) = detail.as_object() {
                let code = object
                    .get("code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let message = object
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let combined = match (code.is_empty(), message.is_empty()) {
                    (false, false) => format!("{code}: {message}"),
                    (false, true) => code.to_string(),
                    (true, false) => message.to_string(),
                    _ => String::new(),
                };
                return truncate_for_display(&combined, 240);
            }
        }
    }
    truncate_for_display(body.trim(), 160)
}
