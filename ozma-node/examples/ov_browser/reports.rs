// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One authenticated fixture session. Browser and node use Unix milliseconds.
use anyhow::{ensure, Context, Result};
use ozma_video::{
    distribution::{Failures, Link, Report, Request, Site},
    reservations::{Demand, Reservations},
};
use serde_json::Value;

// Private to this session. The browser cannot nominate sites, grants, links,
// or bandwidth. Model one direct encrypted video stream to a view-only leaf.
const NODE: Site = 1;
const BROWSER: Site = 2;
const GRANT: u64 = 1;
const STREAM: u64 = 1;
const BPS: u64 = 2_000_000;
const MAX_TTL_MS: u64 = 30_000;

#[derive(Default)]
pub struct BrowserLease {
    reservations: Reservations,
    last_update_ms: u64,
}

impl BrowserLease {
    pub fn update(&mut self, report: &Value, now_ms: u64) -> Result<()> {
        ensure!(now_ms >= self.last_update_ms, "native clock regressed");
        self.last_update_ms = now_ms;
        self.reservations.expire(now_ms);
        let observed_ms = report["observedMs"]
            .as_u64()
            .context("invalid observedMs")?;
        ensure!(observed_ms <= now_ms, "future browser observation");

        // A newer unusable observation supersedes prior evidence. Withdrawal
        // preserves the registry revision even after the lease disappears.
        let expires_ms = match validate(report, observed_ms, now_ms) {
            Ok(deadline) => deadline,
            Err(error) => {
                self.reservations.withdraw(GRANT, BROWSER, observed_ms);
                return Err(error);
            }
        };
        let viewer = Report {
            site: BROWSER,
            grant: GRANT,
            revision: observed_ms,
            observed_ms,
            expires_ms,
            ingress_bps: BPS,
            egress_bps: 0,
            publish: false,
            relay: false,
            view: true,
            opaque_forward: false,
            links: vec![],
        };
        let source = Report {
            site: NODE,
            ingress_bps: 0,
            egress_bps: BPS,
            publish: true,
            view: false,
            links: vec![Link {
                to: BROWSER,
                free_bps: BPS,
                cost: 1,
                encrypted: true,
            }],
            ..viewer
        };
        // Check the viewer first: its revision also fences withdrawals.
        ensure!(
            self.reservations.update(viewer) && self.reservations.update(source),
            "replayed observation or revoked session"
        );
        self.reservations.release(STREAM);
        let request = Request {
            source: NODE,
            grant: GRANT,
            now_ms,
            max_age_ms: MAX_TTL_MS,
            bps: BPS,
            end_to_end: true,
        };
        self.reservations
            .reserve(
                Demand::new(STREAM, request, &[BROWSER], expires_ms),
                &Failures::default(),
            )
            .map_err(|err| anyhow::anyhow!("browser admission failed: {err:?}"))
    }

    pub fn permits(&self, now_ms: u64) -> bool {
        self.reservations
            .permits(STREAM, BROWSER, now_ms, &Failures::default())
    }

    pub fn revoke(&mut self) {
        self.reservations.revoke(GRANT);
    }
}

fn validate(report: &Value, observed_ms: u64, now_ms: u64) -> Result<u64> {
    let expires_ms = report["expiresMs"].as_u64().context("invalid expiresMs")?;
    ensure!(expires_ms > now_ms, "expired browser observation");
    ensure!(expires_ms - observed_ms <= MAX_TTL_MS, "excessive TTL");
    for key in ["processMs", "decodeMs", "encodeMs"] {
        let sample = &report[key];
        if key != "processMs" && sample.is_null() {
            continue;
        }
        ensure!(
            sample
                .as_f64()
                .is_some_and(|ms| ms.is_finite() && ms >= 0.0),
            "missing or invalid {key}"
        );
    }
    Ok(expires_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn observation(at: u64) -> Value {
        json!({"observedMs": at, "expiresMs": at + 100, "processMs": 0,
            "decodeMs": null, "encodeMs": null, "memoryGiB": null,
            "encode": false, "decode": false, "gpu": null})
    }

    #[test]
    fn dispatch_uses_local_route_and_absolute_deadline() {
        let mut lease = BrowserLease::default();
        assert!(!lease.permits(100));
        let mut r = observation(100);
        r["links"] = json!([{"to": 99}]);
        r["grant"] = json!(99);
        lease.update(&r, 110).unwrap();
        let tree = lease.reservations.tree(STREAM).unwrap();
        assert_eq!(tree.parent, [(BROWSER, NODE)].into());
        assert!(!lease.permits(109));
        assert!(lease.permits(199));
        assert!(!lease.permits(200));
    }

    #[test]
    fn refresh_withdrawal_and_revocation_fence_replays() {
        let mut lease = BrowserLease::default();
        lease.update(&observation(100), 100).unwrap();
        lease.update(&observation(150), 150).unwrap();
        assert!(lease.update(&observation(100), 160).is_err());
        assert!(lease.permits(201));
        let mut missing = observation(202);
        missing["processMs"] = Value::Null;
        assert!(lease.update(&missing, 202).is_err());
        assert!(!lease.permits(202));
        assert!(lease.update(&observation(202), 203).is_err());
        lease.update(&observation(204), 204).unwrap();
        assert!(lease.update(&missing, 205).is_err());
        assert!(lease.permits(205));
        lease.revoke();
        assert!(!lease.permits(205));
        assert!(lease.update(&observation(206), 206).is_err());
    }

    #[test]
    fn rejects_invalid_times_and_measurements() {
        let mut lease = BrowserLease::default();
        assert!(lease.update(&observation(0), 100).is_err());
        assert!(lease.update(&observation(101), 100).is_err());
        for (key, value) in [
            ("expiresMs", json!(101 + MAX_TTL_MS)),
            ("processMs", json!(-0.1)),
            ("decodeMs", json!(false)),
            ("encodeMs", json!("1")),
        ] {
            let mut r = observation(100);
            r[key] = value;
            assert!(BrowserLease::default().update(&r, 100).is_err());
        }
        lease.update(&observation(100), 100).unwrap();
        assert!(lease.update(&observation(101), 99).is_err());
    }
}
