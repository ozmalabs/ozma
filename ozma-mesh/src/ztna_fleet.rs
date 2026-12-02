// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Identity-aware ZTNA ACLs, Fleet/MDM compliance posture, and link quality monitoring (Pillar 5).

use serde::{Deserialize, Serialize};

/// Host security & health posture reported by an `ozma-node`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePosture {
    pub node_id: String,
    pub os: String,
    pub disk_encrypted: bool,
    pub firewall_enabled: bool,
    pub recovery_key_escrowed: bool,
    pub healthy: bool,
    pub installed_packages: Vec<String>,
}

/// Zero-Trust rule effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZtnaEffect {
    Allow,
    Deny,
}

/// Identity- and posture-aware ZTNA ACL rule (Tailscale ACL / Cloudflare Access intent).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZtnaRule {
    pub id: String,
    pub identity_groups: Vec<String>,
    pub target_services: Vec<String>,
    pub allowed_ports: Vec<u16>,
    pub require_disk_encryption: bool,
    pub require_healthy: bool,
    pub effect: ZtnaEffect,
}

/// Outcome of evaluating ZTNA access for a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZtnaDecision {
    pub allowed: bool,
    pub matched_rule_id: Option<String>,
    pub reason: String,
}

/// Evaluate Zero-Trust network access (default deny).
#[must_use]
pub fn evaluate_ztna_access(
    rules: &[ZtnaRule],
    identity_group: &str,
    posture: &DevicePosture,
    service: &str,
    port: u16,
) -> ZtnaDecision {
    for rule in rules {
        let group_ok = rule
            .identity_groups
            .iter()
            .any(|g| g == "*" || g == identity_group);
        let svc_ok = rule
            .target_services
            .iter()
            .any(|s| s == "*" || s == service);
        let port_ok = rule.allowed_ports.is_empty() || rule.allowed_ports.contains(&port);
        if !(group_ok && svc_ok && port_ok) {
            continue;
        }
        if rule.effect == ZtnaEffect::Deny {
            return ZtnaDecision {
                allowed: false,
                matched_rule_id: Some(rule.id.clone()),
                reason: "explicit deny rule".to_owned(),
            };
        }
        if rule.require_disk_encryption && !posture.disk_encrypted {
            return ZtnaDecision {
                allowed: false,
                matched_rule_id: Some(rule.id.clone()),
                reason: "disk encryption required".to_owned(),
            };
        }
        if rule.require_healthy && !posture.healthy {
            return ZtnaDecision {
                allowed: false,
                matched_rule_id: Some(rule.id.clone()),
                reason: "healthy node posture required".to_owned(),
            };
        }
        return ZtnaDecision {
            allowed: true,
            matched_rule_id: Some(rule.id.clone()),
            reason: "allowed by ZTNA rule".to_owned(),
        };
    }

    ZtnaDecision {
        allowed: false,
        matched_rule_id: None,
        reason: "default deny".to_owned(),
    }
}

/// Declarative Fleet / MDM compliance policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetPolicySpec {
    pub policy_id: String,
    pub enforce_disk_encryption: bool,
    pub enforce_firewall: bool,
    pub require_recovery_key_escrow: bool,
    pub required_packages: Vec<String>,
}

/// Compliance evaluation report for a node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetComplianceReport {
    pub node_id: String,
    pub compliant: bool,
    pub violations: Vec<String>,
}

/// Evaluate a node's [`DevicePosture`] against a [`FleetPolicySpec`].
#[must_use]
pub fn evaluate_fleet_compliance(
    policy: &FleetPolicySpec,
    posture: &DevicePosture,
) -> FleetComplianceReport {
    let mut violations = Vec::new();
    if policy.enforce_disk_encryption && !posture.disk_encrypted {
        violations.push("disk_encryption_disabled".to_owned());
    }
    if policy.enforce_firewall && !posture.firewall_enabled {
        violations.push("firewall_disabled".to_owned());
    }
    if policy.require_recovery_key_escrow && !posture.recovery_key_escrowed {
        violations.push("recovery_key_not_escrowed".to_owned());
    }
    for pkg in &policy.required_packages {
        if !posture.installed_packages.iter().any(|p| p == pkg) {
            violations.push(format!("missing_package:{pkg}"));
        }
    }
    FleetComplianceReport {
        node_id: posture.node_id.clone(),
        compliant: violations.is_empty(),
        violations,
    }
}

/// Network monitoring telemetry sample for a mesh peer (Smokeping / NetFlow intent).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinkQualitySample {
    pub peer_id: String,
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    pub packet_loss_pct: f64,
    pub throughput_mbps: f64,
}

/// Aggregated network health summary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NetworkHealthSummary {
    pub sample_count: usize,
    pub avg_rtt_ms: f64,
    pub max_jitter_ms: f64,
    pub max_packet_loss_pct: f64,
    pub degraded: bool,
}

/// Summarize link quality samples across mesh peers.
#[must_use]
pub fn summarize_network_health(samples: &[LinkQualitySample]) -> NetworkHealthSummary {
    if samples.is_empty() {
        return NetworkHealthSummary {
            sample_count: 0,
            avg_rtt_ms: 0.0,
            max_jitter_ms: 0.0,
            max_packet_loss_pct: 0.0,
            degraded: false,
        };
    }
    let avg_rtt = samples.iter().map(|s| s.rtt_ms).sum::<f64>() / samples.len() as f64;
    let max_jitter = samples.iter().map(|s| s.jitter_ms).fold(0.0_f64, f64::max);
    let max_loss = samples
        .iter()
        .map(|s| s.packet_loss_pct)
        .fold(0.0_f64, f64::max);
    let degraded = max_loss > 2.0 || avg_rtt > 150.0 || max_jitter > 30.0;
    NetworkHealthSummary {
        sample_count: samples.len(),
        avg_rtt_ms: avg_rtt,
        max_jitter_ms: max_jitter,
        max_packet_loss_pct: max_loss,
        degraded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ztna_fleet_compliance_and_network_health() {
        let posture = DevicePosture {
            node_id: "laptop-1".to_owned(),
            os: "linux".to_owned(),
            disk_encrypted: true,
            firewall_enabled: true,
            recovery_key_escrowed: true,
            healthy: true,
            installed_packages: vec!["ozma-node".to_owned(), "wireguard".to_owned()],
        };
        let rules = vec![ZtnaRule {
            id: "allow-eng".to_owned(),
            identity_groups: vec!["engineering".to_owned()],
            target_services: vec!["ssh".to_owned(), "controller".to_owned()],
            allowed_ports: vec![22, 8443],
            require_disk_encryption: true,
            require_healthy: true,
            effect: ZtnaEffect::Allow,
        }];

        let ok = evaluate_ztna_access(&rules, "engineering", &posture, "ssh", 22);
        assert!(ok.allowed);

        let unencrypted = DevicePosture {
            disk_encrypted: false,
            ..posture.clone()
        };
        let denied = evaluate_ztna_access(&rules, "engineering", &unencrypted, "ssh", 22);
        assert!(!denied.allowed);
        assert_eq!(denied.reason, "disk encryption required");

        let policy = FleetPolicySpec {
            policy_id: "corp-baseline".to_owned(),
            enforce_disk_encryption: true,
            enforce_firewall: true,
            require_recovery_key_escrow: true,
            required_packages: vec!["ozma-node".to_owned()],
        };
        assert!(evaluate_fleet_compliance(&policy, &posture).compliant);
        assert!(!evaluate_fleet_compliance(&policy, &unencrypted).compliant);

        let health = summarize_network_health(&[
            LinkQualitySample {
                peer_id: "p1".to_owned(),
                rtt_ms: 12.0,
                jitter_ms: 1.5,
                packet_loss_pct: 0.0,
                throughput_mbps: 940.0,
            },
            LinkQualitySample {
                peer_id: "p2".to_owned(),
                rtt_ms: 28.0,
                jitter_ms: 4.0,
                packet_loss_pct: 0.2,
                throughput_mbps: 500.0,
            },
        ]);
        assert!(!health.degraded);
        assert_eq!(health.sample_count, 2);
    }
}
