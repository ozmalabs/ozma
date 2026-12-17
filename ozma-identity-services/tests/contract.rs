// SPDX-License-Identifier: AGPL-3.0-only
//! The crate manifest against the contract (`fixtures/contract-manifest.json`,
//! copied from `capabilities/identity-services/`): the same routes,
//! resources, provides and dispatch, with only the documented deltas; and
//! answers against the payload schemas (`fixtures/contract.schema.json`).

mod support;

use serde_json::{json, Value};
use support::*;

#[test]
fn manifest_deltas_are_the_documented_ones() {
    let c = fixture("contract-manifest.json")["manifest"].clone();
    let m = read_json("manifest.json")["manifest"].clone();
    for k in ["id", "provides", "events", "resources", "dispatch", "origin"] {
        assert_eq!(m[k], c[k], "{k}");
    }
    assert_eq!(m["implementation"], "rust-process");
    assert_eq!(m["contract"], json!({"major": 1, "minor": 4}));
    assert_eq!(m["requires"][0]["min_minor"], 7);
    let routes = m["routes"].as_array().unwrap();
    assert_eq!(routes.len(), 10, "core owns browser logout, password login, and JWKS");
    assert!(!routes.iter().any(|r| r["id"] == "auth.logout.read" || r["id"] == "auth.jwks.public"));
    assert!(routes.iter().any(|r| r["id"] == "auth.authorize.public" && r["browser_session"] == "optional"));
    assert!(routes.iter().any(|r| r["id"] == "auth.userinfo.public" && r["browser_session"] == "optional" && r["credential"]["kind"] == "oidc_access_token"));
    assert_eq!(m["entrypoint"], "ozma-identity-services-capability");
    assert!(m.get("worker_group").is_none(), "worker_group is python-process only");
    let got: Vec<&str> = m["requires"][0]["methods"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(got, ["sessions.create", "identity.public_keys", "identity.sign", "secrets.close", "secrets.open", "secrets.seal", "secrets.unseal", "settings.get", "users.get"]);
}

fn required(schema: &Value, def: &str) -> Vec<String> {
    schema["$defs"][def]["required"].as_array().map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect()).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_match_the_payload_schemas() {
    let s = fixture("contract.schema.json");
    for scenario in ["off", "http"] {
        let h = Harness::scenario(scenario).await;
        let d = h.get("/.well-known/openid-configuration", "", None, None).await.json();
        for k in required(&s, "http.well-known.openid-configuration.public.GET.response") {
            assert!(d.get(&k).is_some(), "{scenario}: discovery {k}");
        }
        let p = h.get("/api/v1/vault/backup-paths", "", fixture_principal("read"), None).await.json();
        assert!(p["paths"].is_array());
        let o = h
            .edge("POST", "/api/v1/vault/oidc", "", vec![("content-type".into(), "application/json".into())], Some(br#"{"client_id":"a","client_secret":"b","issuer_url":"c"}"#.to_vec()), fixture_principal("admin"), None)
            .await
            .json();
        for k in required(&s, "http.vault.oidc.admin.POST.response") {
            assert!(o.get(&k).is_some());
        }
        assert!(o["ok"].is_boolean() && o["message"].is_string());
        // rpc: exactly {valid, user_id}.
        let v = h.validate("nope").await;
        let allowed: Vec<String> = s["$defs"]["rpc.idp.validate_session.response"]["properties"].as_object().unwrap().keys().cloned().collect();
        assert!(v.as_object().unwrap().keys().all(|k| allowed.contains(k)));
        assert_eq!(v, json!({"valid": false, "user_id": null}));
    }
}
