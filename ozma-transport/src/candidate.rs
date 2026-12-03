// SPDX-License-Identifier: AGPL-3.0-only
//! Host, server-reflexive and relay candidate gathering.
//!
//! A candidate is a concrete path to the node's QUIC endpoint. Host candidates
//! come from local interfaces, server-reflexive candidates from a STUN Binding
//! request, and relay candidates from a successful TURN allocation. Relay
//! candidates are never synthesised: if the allocation fails there is no
//! relay candidate and the failure is recorded for diagnostics.
//!
//! Priorities follow ICE conventions: host (1000) > server-reflexive (500) >
//! relay (100). Expiry is an absolute Unix time in milliseconds; a candidate
//! with `expires_at == 0` is treated as non-expiring.

use std::collections::HashSet;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ozma_protocol::{
    TransportCandidate, TransportCandidateKind, TransportMode, TransportPreference, TurnRelay,
};
use thiserror::Error;

use crate::director::LinkQuality;
use crate::offer::{SessionOfferBuilder, TransportDescriptorBuilder};

use ozma_turn::{
    StunClient, StunServer, TurnAllocation, TurnClient, TurnConfig, TurnCredentials, TurnError,
    TurnServer,
};

/// Host candidate priority.
pub const HOST_PRIORITY: u32 = 1000;
/// Server-reflexive candidate priority.
pub const SERVER_REFLEXIVE_PRIORITY: u32 = 500;
/// Relay candidate priority.
pub const RELAY_PRIORITY: u32 = 100;
/// Default candidate lifetime when the caller does not provide a session TTL.
pub const DEFAULT_CANDIDATE_TTL: Duration = Duration::from_secs(3600);

/// Candidate gathering failures. Individual server failures are recorded on the
/// [`CandidateSet`] instead of aborting the whole gather.
#[derive(Debug, Error)]
pub enum CandidateError {
    /// Invalid environment or URL configuration.
    #[error("invalid candidate configuration: {0}")]
    Config(String),
    /// A TURN configuration error.
    #[error(transparent)]
    Turn(#[from] TurnError),
}

/// Whether relay candidates are gathered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RelayPolicy {
    /// Allocate a relay only when the session explicitly needs one.
    #[default]
    Auto,
    /// Always allocate when TURN is configured.
    Always,
    /// Never allocate a relay.
    Never,
}

impl RelayPolicy {
    /// Parse `OZMA_TURN_ALLOCATE`.
    pub fn parse(value: &str) -> std::result::Result<Self, CandidateError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "always" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            other => Err(CandidateError::Config(format!(
                "OZMA_TURN_ALLOCATE='{other}' must be auto, always or never"
            ))),
        }
    }
}

/// TURN/STUN configuration, normally loaded from the environment.
///
/// Credentials are the explicit injection point: Q1 development uses
/// `OZMA_TURN_USERNAME`/`OZMA_TURN_PASSWORD`, while the controller/Connect can
/// populate [`CandidateConfig::turn_credentials`] with short-lived session
/// credentials in Q2.
#[derive(Clone, Debug, Default)]
pub struct CandidateConfig {
    /// TURN servers to try, in order.
    pub turn_servers: Vec<TurnServer>,
    /// STUN servers to query for server-reflexive candidates.
    pub stun_servers: Vec<StunServer>,
    /// TURN long-term credentials, when configured.
    pub turn_credentials: Option<TurnCredentials>,
    /// Relay allocation policy.
    pub relay_policy: RelayPolicy,
}

impl CandidateConfig {
    /// Load `OZMA_TURN_SERVERS`, `OZMA_STUN_SERVERS`,
    /// `OZMA_TURN_USERNAME`, `OZMA_TURN_PASSWORD` and `OZMA_TURN_ALLOCATE`.
    pub fn from_env() -> std::result::Result<Self, CandidateError> {
        let turn = std::env::var("OZMA_TURN_SERVERS").ok();
        let stun = std::env::var("OZMA_STUN_SERVERS").ok();
        let username = std::env::var("OZMA_TURN_USERNAME").ok();
        let password = std::env::var("OZMA_TURN_PASSWORD").ok();
        let policy = std::env::var("OZMA_TURN_ALLOCATE").ok();
        let mut config = Self::parse(
            turn.as_deref(),
            stun.as_deref(),
            username.as_deref(),
            password.as_deref(),
        )?;
        if let Some(policy) = policy {
            config.relay_policy = RelayPolicy::parse(&policy)?;
        }
        Ok(config)
    }

    /// Parse comma-separated server lists and optional development credentials.
    pub fn parse(
        turn_servers: Option<&str>,
        stun_servers: Option<&str>,
        username: Option<&str>,
        password: Option<&str>,
    ) -> std::result::Result<Self, CandidateError> {
        let mut config = Self {
            turn_servers: parse_turn_servers(turn_servers)?,
            stun_servers: parse_stun_servers(stun_servers)?,
            turn_credentials: None,
            relay_policy: RelayPolicy::Auto,
        };
        match (username, password) {
            (Some(username), Some(password)) => {
                if !username.is_empty() || !password.is_empty() {
                    let credentials = TurnCredentials::new(username, password);
                    credentials.validate()?;
                    config.turn_credentials = Some(credentials);
                }
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err(CandidateError::Config(
                    "OZMA_TURN_USERNAME and OZMA_TURN_PASSWORD must be set together".to_string(),
                ));
            }
            (None, None) => {}
        }
        Ok(config)
    }

    /// True when any TURN server is configured.
    pub fn has_turn(&self) -> bool {
        !self.turn_servers.is_empty()
    }

    /// Build the session relay configuration for the first configured server.
    ///
    /// `None` when no TURN server or no credentials are configured. The
    /// credentials are moved into the returned value and remain redacted from
    /// its `Debug`.
    pub fn relay_config(&self) -> Option<ozma_turn::TurnRelayConfig> {
        let server = self.turn_servers.first().cloned()?;
        let credentials = self.turn_credentials.clone()?;
        ozma_turn::TurnRelayConfig::new(server, credentials).ok()
    }
}

fn parse_turn_servers(value: Option<&str>) -> std::result::Result<Vec<TurnServer>, CandidateError> {
    split_list(value)
        .into_iter()
        .map(|entry| TurnServer::parse(entry).map_err(CandidateError::from))
        .collect()
}

fn parse_stun_servers(value: Option<&str>) -> std::result::Result<Vec<StunServer>, CandidateError> {
    split_list(value)
        .into_iter()
        .map(|entry| StunServer::parse(entry).map_err(CandidateError::from))
        .collect()
}

fn split_list(value: Option<&str>) -> Vec<&str> {
    value
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Gathers candidates for one local transport endpoint.
#[derive(Clone, Debug)]
pub struct CandidateGatherer {
    config: CandidateConfig,
    local_port: u16,
    certificate_fingerprint: Option<String>,
    ttl: Duration,
    probe_timeout: Duration,
}

impl CandidateGatherer {
    /// Create a gatherer for a local UDP port.
    pub fn new(config: CandidateConfig, local_port: u16) -> Self {
        Self {
            config,
            local_port,
            certificate_fingerprint: None,
            ttl: DEFAULT_CANDIDATE_TTL,
            probe_timeout: Duration::from_secs(2),
        }
    }

    /// Pin the node certificate fingerprint on every candidate.
    pub fn with_certificate_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.certificate_fingerprint = Some(fingerprint.into());
        self
    }

    /// Set the candidate lifetime, normally the session TTL.
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// Set the STUN/TURN request timeout.
    pub fn with_probe_timeout(mut self, timeout: Duration) -> Self {
        self.probe_timeout = timeout;
        self
    }

    /// Local configuration.
    pub fn config(&self) -> &CandidateConfig {
        &self.config
    }

    /// Gather host candidates synchronously. This never touches the network.
    pub fn host_candidates(&self) -> Vec<TransportCandidate> {
        let expires_at = now_ms().saturating_add(self.ttl.as_millis() as u64);
        host_candidates(
            self.local_port,
            expires_at,
            self.certificate_fingerprint.as_deref(),
        )
    }

    /// Gather a host-only [`CandidateSet`] without touching the network.
    pub fn gather_hosts(&self) -> CandidateSet {
        let mut set = CandidateSet::new();
        let hosts = self.host_candidates();
        if hosts.is_empty() {
            set.record_error("no local interfaces produced a host candidate");
        }
        set.extend(hosts);
        set
    }

    /// Gather host candidates, STUN server-reflexive candidates, and (when
    /// needed and configured) TURN relay candidates.
    ///
    /// `need_relay` is true when the session explicitly prefers a relay. A
    /// configured [`RelayPolicy::Always`] also allocates; `Never` suppresses
    /// even an explicit relay preference.
    pub async fn gather(&self, need_relay: bool) -> CandidateSet {
        let mut set = self.gather_hosts();
        let expires_at = now_ms().saturating_add(self.ttl.as_millis() as u64);

        for server in &self.config.stun_servers {
            match StunClient::binding(server, self.probe_timeout).await {
                Ok(binding) => set.push(TransportCandidate {
                    kind: TransportCandidateKind::ServerReflexive,
                    mode: TransportMode::Quic,
                    endpoint: binding.mapped_addr.to_string(),
                    priority: SERVER_REFLEXIVE_PRIORITY,
                    expires_at,
                    certificate_fingerprint: self.certificate_fingerprint.clone(),
                    relay: None,
                }),
                Err(error) => {
                    set.record_error(format!("STUN {} failed: {error}", server.authority()))
                }
            }
        }

        let allocate = self.config.relay_policy != RelayPolicy::Never
            && (need_relay || self.config.relay_policy == RelayPolicy::Always);
        if allocate {
            match &self.config.turn_credentials {
                Some(credentials) => {
                    for server in &self.config.turn_servers {
                        let lifetime = self.ttl.min(Duration::from_secs(3600));
                        let config = TurnConfig::default()
                            .with_lifetime(lifetime)
                            .with_request_timeout(self.probe_timeout);
                        match TurnClient::allocate_with_config(
                            server,
                            credentials,
                            server.transport,
                            config,
                        )
                        .await
                        {
                            Ok(allocation) => {
                                let candidate = relay_candidate(
                                    server,
                                    credentials,
                                    &allocation,
                                    self.certificate_fingerprint.as_deref(),
                                );
                                set.push_relay(candidate, allocation);
                            }
                            Err(error) => set.record_error(format!(
                                "TURN {} failed: {error}",
                                server.authority()
                            )),
                        }
                    }
                }
                None => {
                    set.record_error("a relay is required but TURN credentials are not configured")
                }
            }
        }
        set
    }
}

/// One candidate list plus the allocations that keep relay candidates alive.
pub struct CandidateSet {
    candidates: Vec<TransportCandidate>,
    relays: Vec<RelayLease>,
    errors: Vec<String>,
}

/// A relay candidate paired with its live allocation.
pub struct RelayLease {
    /// Advertised relay candidate.
    pub candidate: TransportCandidate,
    /// TURN allocation that must stay alive while the candidate is offered.
    pub allocation: TurnAllocation,
}

impl fmt::Debug for CandidateSet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CandidateSet")
            .field("candidates", &self.candidates)
            .field("relays", &self.relays.len())
            .field("errors", &self.errors)
            .finish()
    }
}

impl CandidateSet {
    /// An empty set.
    pub fn new() -> Self {
        Self {
            candidates: Vec::new(),
            relays: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// All candidates, including expired ones.
    pub fn candidates(&self) -> &[TransportCandidate] {
        &self.candidates
    }

    /// Live allocations backing relay candidates.
    pub fn relay_allocations(&self) -> impl Iterator<Item = &TurnAllocation> {
        self.relays.iter().map(|lease| &lease.allocation)
    }

    /// True when no candidate was gathered.
    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }

    /// Diagnostics for STUN/TURN servers that failed.
    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    /// Candidates that are still valid at `now_ms`, in priority order.
    pub fn active(&self, now_ms: u64) -> Vec<&TransportCandidate> {
        active_candidates(&self.candidates, now_ms)
    }

    /// Add every candidate to a transport descriptor.
    pub fn attach_descriptor(
        &self,
        builder: TransportDescriptorBuilder,
    ) -> TransportDescriptorBuilder {
        builder.candidates(self.candidates.clone())
    }

    /// Add every candidate to the session-wide offer list.
    pub fn attach_offer(&self, builder: SessionOfferBuilder) -> SessionOfferBuilder {
        builder.candidates(self.candidates.clone())
    }

    fn push(&mut self, candidate: TransportCandidate) {
        self.candidates.push(candidate);
    }

    fn extend(&mut self, candidates: impl IntoIterator<Item = TransportCandidate>) {
        self.candidates.extend(candidates);
    }

    fn push_relay(&mut self, candidate: TransportCandidate, allocation: TurnAllocation) {
        self.candidates.push(candidate.clone());
        self.relays.push(RelayLease {
            candidate,
            allocation,
        });
    }

    fn record_error(&mut self, error: impl Into<String>) {
        self.errors.push(error.into());
    }
}

impl Default for CandidateSet {
    fn default() -> Self {
        Self::new()
    }
}

/// Host candidates for `local_port` from every usable local interface.
pub fn host_candidates(
    local_port: u16,
    expires_at: u64,
    certificate_fingerprint: Option<&str>,
) -> Vec<TransportCandidate> {
    if local_port == 0 {
        return Vec::new();
    }
    let mut addresses = Vec::new();
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            let ip = interface.ip();
            if ip.is_unspecified() || ip.is_multicast() || interface.addr.is_link_local() {
                continue;
            }
            addresses.push(ip);
        }
    }
    let mut seen = HashSet::new();
    addresses.retain(|ip| seen.insert(*ip));
    addresses.sort();
    candidates_for_addresses(&addresses, local_port, expires_at, certificate_fingerprint)
}

/// Build host candidates from a fixed address list.
///
/// Split from interface discovery so IPv4 and IPv6 formatting can be tested
/// without depending on the host's network configuration.
fn candidates_for_addresses(
    addresses: &[IpAddr],
    local_port: u16,
    expires_at: u64,
    certificate_fingerprint: Option<&str>,
) -> Vec<TransportCandidate> {
    let mut seen = HashSet::new();
    let mut addresses = addresses.to_vec();
    addresses.retain(|ip| seen.insert(*ip));
    addresses.sort();
    addresses
        .into_iter()
        .map(|ip| TransportCandidate {
            kind: TransportCandidateKind::Host,
            mode: TransportMode::Quic,
            endpoint: SocketAddr::new(ip, local_port).to_string(),
            priority: HOST_PRIORITY,
            expires_at,
            certificate_fingerprint: certificate_fingerprint.map(str::to_string),
            relay: None,
        })
        .collect()
}

/// Filter expired candidates and sort by descending priority, then by kind
/// (host before server-reflexive before relay) and endpoint.
pub fn active_candidates(
    candidates: &[TransportCandidate],
    now_ms: u64,
) -> Vec<&TransportCandidate> {
    let mut active: Vec<&TransportCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.expires_at == 0 || candidate.expires_at > now_ms)
        .collect();
    active.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| kind_rank(b.kind).cmp(&kind_rank(a.kind)))
            .then_with(|| a.endpoint.cmp(&b.endpoint))
    });
    active
}

fn kind_rank(kind: TransportCandidateKind) -> u8 {
    match kind {
        TransportCandidateKind::Host => 3,
        TransportCandidateKind::ServerReflexive => 2,
        TransportCandidateKind::Relay => 1,
    }
}

/// A measured path chosen from a candidate list.
#[derive(Clone, Debug, PartialEq)]
pub struct CandidateChoice {
    /// The winning candidate.
    pub candidate: TransportCandidate,
    /// Measurement supplied by the probe.
    pub quality: LinkQuality,
}

impl CandidateChoice {
    /// Convert to the measured candidate type used by [`TransportDirector`].
    pub fn into_measured(self) -> crate::director::TransportCandidate {
        let endpoint = self.candidate.endpoint.clone();
        let mut builder = match self.candidate.mode {
            TransportMode::Quic => TransportDescriptorBuilder::quic(endpoint),
            TransportMode::Relay => TransportDescriptorBuilder::relay(endpoint),
            mode => TransportDescriptorBuilder::new(mode).endpoint(endpoint),
        }
        .candidate(self.candidate.clone());
        if let Some(fingerprint) = &self.candidate.certificate_fingerprint {
            builder = builder.certificate_fingerprint(fingerprint.clone());
        }
        crate::director::TransportCandidate::new(builder.build(), self.quality)
    }
}

/// Tries candidates in priority order and keeps the winner for a stability
/// window before probing again.
#[derive(Clone, Debug)]
pub struct CandidateDirector {
    stability_window: Duration,
    selected: Option<StableSelection>,
    failed: HashSet<String>,
}

#[derive(Clone, Debug)]
struct StableSelection {
    candidate: TransportCandidate,
    quality: LinkQuality,
    chosen_at: Instant,
}

impl CandidateDirector {
    /// Create a director that keeps a winner for `stability_window`.
    pub fn new(stability_window: Duration) -> Self {
        Self {
            stability_window,
            selected: None,
            failed: HashSet::new(),
        }
    }

    /// Two seconds of stability, matching the director's session policy.
    pub fn with_defaults() -> Self {
        Self::new(Duration::from_secs(2))
    }

    /// The current winner, if any.
    pub fn selected(&self) -> Option<&TransportCandidate> {
        self.selected.as_ref().map(|selection| &selection.candidate)
    }

    /// Demote an endpoint after a path failure and allow re-selection.
    pub fn demote(&mut self, endpoint: &str) {
        self.failed.insert(endpoint.to_string());
        if self
            .selected
            .as_ref()
            .is_some_and(|selection| selection.candidate.endpoint == endpoint)
        {
            self.selected = None;
        }
    }

    /// Forget selection state, for example when the session reconnects.
    pub fn reset(&mut self) {
        self.selected = None;
        self.failed.clear();
    }

    /// Select a path. `probe` returns a measurement for a candidate or `None`
    /// when the path is not usable; it is called in priority order until one
    /// succeeds. A current winner inside the stability window is returned
    /// without probing.
    pub fn select<F>(
        &mut self,
        candidates: &[TransportCandidate],
        now_ms: u64,
        mut probe: F,
    ) -> Option<CandidateChoice>
    where
        F: FnMut(&TransportCandidate) -> Option<LinkQuality>,
    {
        if let Some(selection) = &self.selected {
            let stable = selection.chosen_at.elapsed() < self.stability_window;
            let still_offered = candidates.iter().any(|candidate| {
                candidate.endpoint == selection.candidate.endpoint
                    && (candidate.expires_at == 0 || candidate.expires_at > now_ms)
            });
            if stable && still_offered && !self.failed.contains(&selection.candidate.endpoint) {
                return Some(CandidateChoice {
                    candidate: selection.candidate.clone(),
                    quality: selection.quality,
                });
            }
        }
        for candidate in active_candidates(candidates, now_ms) {
            if self.failed.contains(&candidate.endpoint) {
                continue;
            }
            if let Some(quality) = probe(candidate) {
                self.selected = Some(StableSelection {
                    candidate: candidate.clone(),
                    quality,
                    chosen_at: Instant::now(),
                });
                return Some(CandidateChoice {
                    candidate: candidate.clone(),
                    quality,
                });
            }
            self.failed.insert(candidate.endpoint.clone());
        }
        None
    }
}

fn relay_candidate(
    server: &TurnServer,
    credentials: &TurnCredentials,
    allocation: &TurnAllocation,
    certificate_fingerprint: Option<&str>,
) -> TransportCandidate {
    let lifetime = allocation.lifetime().as_secs();
    TransportCandidate {
        kind: TransportCandidateKind::Relay,
        mode: TransportMode::Relay,
        endpoint: allocation.relay_addr().to_string(),
        priority: RELAY_PRIORITY,
        expires_at: now_ms().saturating_add(lifetime.saturating_mul(1000)),
        certificate_fingerprint: certificate_fingerprint.map(str::to_string),
        relay: Some(TurnRelay {
            server: server.authority(),
            realm: String::new(),
            nonce: String::new(),
            username: credentials.username.clone(),
            credential: credentials.password.clone(),
            transport: TransportMode::Relay,
            ttl_seconds: lifetime,
            permission_ips: Vec::new(),
        }),
    }
}

/// Map a session's transport preference to "a relay is required".
pub fn session_needs_relay(preference: TransportPreference) -> bool {
    preference == TransportPreference::Relay
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Probe a candidate list once and return the winner without a stability
/// window. Useful for diagnostics.
pub fn select_once<F>(
    candidates: &[TransportCandidate],
    now_ms: u64,
    mut probe: F,
) -> Option<CandidateChoice>
where
    F: FnMut(&TransportCandidate) -> Option<LinkQuality>,
{
    let mut director = CandidateDirector::new(Duration::ZERO);
    director.select(candidates, now_ms, |candidate| probe(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::offer::TransportDescriptorBuilder;
    use ozma_protocol::{SessionOffer, TransportPreference};
    use ozma_turn::test_server::{TestServerConfig, TestTurnServer};

    fn candidate(
        kind: TransportCandidateKind,
        endpoint: &str,
        priority: u32,
        expires_at: u64,
    ) -> TransportCandidate {
        TransportCandidate {
            kind,
            mode: if kind == TransportCandidateKind::Relay {
                TransportMode::Relay
            } else {
                TransportMode::Quic
            },
            endpoint: endpoint.to_string(),
            priority,
            expires_at,
            certificate_fingerprint: None,
            relay: None,
        }
    }

    #[test]
    fn config_parses_turn_and_stun_lists() {
        let config = CandidateConfig::parse(
            Some("turn:relay.example:3478?transport=udp, turn:[2001:db8::1]:3479?transport=tcp"),
            Some("stun:stun.example:3478"),
            Some("user"),
            Some("pass"),
        )
        .unwrap();
        assert_eq!(config.turn_servers.len(), 2);
        assert_eq!(config.turn_servers[0].host, "relay.example");
        assert_eq!(config.turn_servers[1].host, "2001:db8::1");
        assert_eq!(config.stun_servers.len(), 1);
        assert!(config.turn_credentials.is_some());
        assert_eq!(config.relay_policy, RelayPolicy::Auto);
    }

    #[test]
    fn config_rejects_half_credentials_and_bad_policy() {
        assert!(CandidateConfig::parse(None, None, Some("user"), None).is_err());
        assert!(RelayPolicy::parse("sometimes").is_err());
        assert_eq!(RelayPolicy::parse("always").unwrap(), RelayPolicy::Always);
        assert_eq!(RelayPolicy::parse("never").unwrap(), RelayPolicy::Never);
    }

    #[test]
    fn candidates_order_by_priority_and_expire() {
        let now = 1_700_000_000_000;
        let candidates = vec![
            candidate(
                TransportCandidateKind::Relay,
                "relay:1",
                RELAY_PRIORITY,
                now + 1000,
            ),
            candidate(
                TransportCandidateKind::Host,
                "host:1",
                HOST_PRIORITY,
                now + 1000,
            ),
            candidate(
                TransportCandidateKind::ServerReflexive,
                "srflx:1",
                SERVER_REFLEXIVE_PRIORITY,
                now + 1000,
            ),
            candidate(
                TransportCandidateKind::Host,
                "host:expired",
                HOST_PRIORITY,
                now - 1,
            ),
        ];
        let active = active_candidates(&candidates, now);
        let endpoints: Vec<_> = active
            .iter()
            .map(|candidate| candidate.endpoint.as_str())
            .collect();
        assert_eq!(endpoints, vec!["host:1", "srflx:1", "relay:1"]);
    }

    #[test]
    fn host_candidates_include_ipv4_and_ipv6_addresses() {
        let candidates = candidates_for_addresses(
            &[
                "2001:db8::10".parse().unwrap(),
                "192.0.2.10".parse().unwrap(),
                "2001:db8::10".parse().unwrap(),
                "192.0.2.10".parse().unwrap(),
            ],
            4433,
            0,
            Some("sha256:test"),
        );
        let endpoints: Vec<_> = candidates
            .iter()
            .map(|candidate| candidate.endpoint.as_str())
            .collect();
        assert_eq!(endpoints, vec!["192.0.2.10:4433", "[2001:db8::10]:4433"]);
        assert!(candidates
            .iter()
            .all(|candidate| candidate.kind == TransportCandidateKind::Host));
    }

    #[test]
    fn zero_expiry_never_expires() {
        let candidates = vec![candidate(TransportCandidateKind::Host, "host:1", 10, 0)];
        assert_eq!(active_candidates(&candidates, u64::MAX).len(), 1);
    }

    #[test]
    fn session_preference_maps_to_relay_need() {
        assert!(session_needs_relay(TransportPreference::Relay));
        assert!(!session_needs_relay(TransportPreference::Auto));
    }

    #[tokio::test]
    async fn gather_produces_host_srflx_and_relay_candidates() {
        let server = TestTurnServer::start_udp().await;
        let config = CandidateConfig {
            turn_servers: vec![server.turn_server(ozma_turn::TurnTransport::Udp)],
            stun_servers: vec![StunServer {
                host: server.address().ip().to_string(),
                port: server.address().port(),
            }],
            turn_credentials: Some(TurnCredentials::new("test-user", "test-password")),
            relay_policy: RelayPolicy::Auto,
        };
        let set = CandidateGatherer::new(config, 4433)
            .with_probe_timeout(Duration::from_secs(1))
            .with_ttl(Duration::from_secs(60))
            .with_certificate_fingerprint("sha256:test")
            .gather(true)
            .await;
        assert!(set.errors().is_empty(), "{:?}", set.errors());
        assert!(set
            .candidates()
            .iter()
            .any(|candidate| candidate.kind == TransportCandidateKind::Host));
        assert!(set
            .candidates()
            .iter()
            .any(|candidate| candidate.kind == TransportCandidateKind::ServerReflexive));
        let relay = set
            .candidates()
            .iter()
            .find(|candidate| candidate.kind == TransportCandidateKind::Relay)
            .expect("relay candidate");
        assert_eq!(relay.mode, TransportMode::Relay);
        assert_eq!(relay.priority, RELAY_PRIORITY);
        assert_eq!(
            relay.certificate_fingerprint.as_deref(),
            Some("sha256:test")
        );
        let relay_info = relay.relay.as_ref().expect("turn relay info");
        assert_eq!(relay_info.username, "test-user");
        assert_eq!(relay_info.credential, "test-password");
        assert!(relay_info.ttl_seconds >= 60);
        assert_eq!(set.relay_allocations().count(), 1);

        let descriptor = set
            .attach_descriptor(TransportDescriptorBuilder::quic("192.0.2.10:4433"))
            .build();
        assert_eq!(descriptor.candidates.len(), set.candidates().len());
        let offer: SessionOffer = set
            .attach_offer(
                SessionOfferBuilder::new("session-1")
                    .token("token")
                    .expires_at(1_700_000_060_000)
                    .transport(descriptor),
            )
            .build()
            .unwrap();
        assert_eq!(offer.candidates.len(), set.candidates().len());
    }

    #[tokio::test]
    async fn relay_candidate_debug_redacts_the_credential() {
        let server = TestTurnServer::start_udp().await;
        let config = CandidateConfig {
            turn_servers: vec![server.turn_server(ozma_turn::TurnTransport::Udp)],
            stun_servers: Vec::new(),
            turn_credentials: Some(TurnCredentials::new("test-user", "test-password")),
            relay_policy: RelayPolicy::Always,
        };
        let set = CandidateGatherer::new(config, 4433)
            .with_probe_timeout(Duration::from_secs(1))
            .gather(false)
            .await;
        let debug = format!("{set:?}");
        assert!(debug.contains("test-user"), "{debug}");
        assert!(!debug.contains("test-password"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
    }

    #[tokio::test]
    async fn relay_is_absent_when_allocation_fails() {
        let server = TestTurnServer::start_udp_with(TestServerConfig {
            password: "right-password".to_string(),
            ..TestServerConfig::default()
        })
        .await;
        let config = CandidateConfig {
            turn_servers: vec![server.turn_server(ozma_turn::TurnTransport::Udp)],
            stun_servers: Vec::new(),
            turn_credentials: Some(TurnCredentials::new("test-user", "wrong-password")),
            relay_policy: RelayPolicy::Always,
        };
        let set = CandidateGatherer::new(config, 4433)
            .with_probe_timeout(Duration::from_secs(1))
            .gather(false)
            .await;
        assert!(!set.errors().is_empty());
        assert!(!set
            .candidates()
            .iter()
            .any(|candidate| candidate.kind == TransportCandidateKind::Relay));
        assert_eq!(set.relay_allocations().count(), 0);
    }

    #[tokio::test]
    async fn relay_is_only_allocated_when_required() {
        let server = TestTurnServer::start_udp().await;
        let config = CandidateConfig {
            turn_servers: vec![server.turn_server(ozma_turn::TurnTransport::Udp)],
            stun_servers: Vec::new(),
            turn_credentials: Some(TurnCredentials::new("test-user", "test-password")),
            relay_policy: RelayPolicy::Auto,
        };
        let gatherer =
            CandidateGatherer::new(config, 4433).with_probe_timeout(Duration::from_secs(1));
        let quiet = gatherer.gather(false).await;
        assert_eq!(server.stats().allocations(), 0);
        assert!(!quiet
            .candidates()
            .iter()
            .any(|candidate| candidate.kind == TransportCandidateKind::Relay));

        let relayed = gatherer.gather(true).await;
        assert_eq!(server.stats().allocations(), 1);
        assert!(relayed
            .candidates()
            .iter()
            .any(|candidate| candidate.kind == TransportCandidateKind::Relay));
    }

    #[test]
    fn candidate_director_prefers_direct_and_falls_back_to_relay() {
        let now = 1_700_000_000_000;
        let direct = candidate(
            TransportCandidateKind::Host,
            "192.0.2.10:4433",
            HOST_PRIORITY,
            now + 60_000,
        );
        let relay = candidate(
            TransportCandidateKind::Relay,
            "192.0.2.20:49152",
            RELAY_PRIORITY,
            now + 60_000,
        );
        let candidates = vec![relay.clone(), direct.clone()];
        let quality = LinkQuality::new(8.0, 1.0, 0.0, 50_000);

        let mut director = CandidateDirector::new(Duration::from_secs(60));
        let mut probed = Vec::new();
        let choice = director
            .select(&candidates, now, |candidate| {
                probed.push(candidate.endpoint.clone());
                Some(quality)
            })
            .expect("direct path");
        assert_eq!(choice.candidate.kind, TransportCandidateKind::Host);
        assert_eq!(probed, vec!["192.0.2.10:4433"]);

        let mut director = CandidateDirector::new(Duration::from_secs(60));
        let choice = director
            .select(&candidates, now, |candidate| {
                (candidate.kind == TransportCandidateKind::Relay).then_some(quality)
            })
            .expect("relay fallback");
        assert_eq!(choice.candidate.kind, TransportCandidateKind::Relay);
        assert_eq!(director.selected().unwrap().endpoint, relay.endpoint);
    }

    #[test]
    fn candidate_director_keeps_the_winner_for_the_stability_window() {
        let now = 1_700_000_000_000;
        let candidates = vec![
            candidate(
                TransportCandidateKind::Host,
                "192.0.2.10:4433",
                HOST_PRIORITY,
                now + 60_000,
            ),
            candidate(
                TransportCandidateKind::Relay,
                "192.0.2.20:49152",
                RELAY_PRIORITY,
                now + 60_000,
            ),
        ];
        let quality = LinkQuality::new(8.0, 1.0, 0.0, 50_000);
        let mut director = CandidateDirector::new(Duration::from_secs(60));
        director
            .select(&candidates, now, |_| Some(quality))
            .expect("first selection");
        let choice = director
            .select(&candidates, now, |_| {
                panic!("stable winner must not be probed")
            })
            .expect("stable selection");
        assert_eq!(choice.candidate.kind, TransportCandidateKind::Host);

        director.demote("192.0.2.10:4433");
        let choice = director
            .select(&candidates, now, |_| Some(quality))
            .expect("relay after demotion");
        assert_eq!(choice.candidate.kind, TransportCandidateKind::Relay);
    }

    #[test]
    fn candidate_director_skips_expired_paths() {
        let now = 1_700_000_000_000;
        let candidates = vec![
            candidate(
                TransportCandidateKind::Host,
                "192.0.2.10:4433",
                HOST_PRIORITY,
                now - 1,
            ),
            candidate(
                TransportCandidateKind::Relay,
                "192.0.2.20:49152",
                RELAY_PRIORITY,
                now + 60_000,
            ),
        ];
        let quality = LinkQuality::new(50.0, 2.0, 0.0, 10_000);
        let mut director = CandidateDirector::new(Duration::from_secs(60));
        let mut probed = Vec::new();
        let choice = director
            .select(&candidates, now, |candidate| {
                probed.push(candidate.endpoint.clone());
                Some(quality)
            })
            .expect("relay path");
        assert_eq!(choice.candidate.kind, TransportCandidateKind::Relay);
        assert_eq!(probed, vec!["192.0.2.20:49152"]);
    }

    #[tokio::test]
    async fn gathered_candidates_convert_to_measured_paths() {
        let candidates = vec![
            candidate(
                TransportCandidateKind::Host,
                "192.0.2.10:4433",
                HOST_PRIORITY,
                0,
            ),
            candidate(
                TransportCandidateKind::Relay,
                "192.0.2.20:49152",
                RELAY_PRIORITY,
                0,
            ),
        ];
        let quality = LinkQuality::new(8.0, 1.0, 0.0, 50_000);
        let mut director = CandidateDirector::new(Duration::ZERO);
        let choice = director
            .select(&candidates, 0, |_| Some(quality))
            .expect("direct");
        let measured = choice.into_measured();
        assert_eq!(measured.descriptor.mode, TransportMode::Quic);
        assert_eq!(
            measured.descriptor.endpoint.as_deref(),
            Some("192.0.2.10:4433")
        );
        assert_eq!(measured.descriptor.candidates.len(), 1);
    }
}
