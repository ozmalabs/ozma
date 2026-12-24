// SPDX-License-Identifier: AGPL-3.0-only
//! Provisional B1. Stop at admission; never attach, register or start a worker.

use ozma_capability::host::{
    edge_response_headers_at, edge_response_headers_for_request_at, Host, HostConfig, NoCoreService,
};
use ozma_capability::manifest::{ManifestDocument, Method};
use ozma_capability::set::{check_route_policy, resolve_egress, CoreDescriptor, RoutePolicy};
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_capability::wire::strict_parse;
use ozma_controller::legacy;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, process::Command, sync::Arc};

fn signed(mut input: Value) -> (ManifestDocument, ManifestVerifier) {
    // The generator emits an unsigned envelope. Only supply the signature slot
    // required by the schema; retain every field in the payload.
    assert!(input.get("signatures").is_none());
    input["signatures"] =
        json!([{"algorithm":"ed25519", "key_id":"placeholder", "signature":"00"}]);
    let mut doc = ManifestDocument::from_value(input.clone()).unwrap();
    doc.signatures.clear();
    let mut seed = [0; 32];
    getrandom::getrandom(&mut seed).unwrap();
    let public_key = sign_with_seed(&mut doc, "ml-dsa-65", "b1-test", &seed).unwrap();
    assert_eq!(doc.raw_manifest, input["manifest"]);
    let verifier = ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: "ml-dsa-65".into(),
        key_id: "b1-test".into(),
        public_key,
    }])
    .unwrap();
    verifier.verify(&doc).unwrap();
    (doc, verifier)
}

fn admit(
    doc: &ManifestDocument,
    verifier: &ManifestVerifier,
    core: CoreDescriptor,
    policy: RoutePolicy,
) -> Result<(), String> {
    let mut config = HostConfig::new(core);
    config.route_policy = policy;
    Host::new(config, verifier.clone(), Arc::new(NoCoreService))
        .admit(doc)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn check_admission(input: Value, policy: &RoutePolicy) -> ManifestDocument {
    let (doc, verifier) = signed(input);
    assert_eq!(doc.id(), "media");
    check_route_policy(&doc.manifest, policy).unwrap();
    admit(
        &doc,
        &verifier,
        legacy::media_abi16_descriptor(),
        policy.clone(),
    )
    .unwrap();
    assert_eq!(
        admit(&doc, &verifier, legacy::core_descriptor(), policy.clone()).unwrap_err(),
        "media: contract ABI 1.6 is not served by core 1.5"
    );
    let denied =
        "media: unauthenticated route branding.configuration.public is not allowed by local policy";
    let current = legacy::route_policy();
    assert_eq!(
        check_route_policy(&doc.manifest, &current)
            .unwrap_err()
            .to_string(),
        denied
    );
    assert_eq!(
        admit(&doc, &verifier, legacy::media_abi16_descriptor(), current).unwrap_err(),
        denied
    );
    doc
}

#[test]
fn synthetic_media_requires_both_transport_and_local_policy() {
    let input = json!({
        "schema":"org.ozma.controller-capability/1",
        "manifest":{
            "id":"media", "version":"0.1.0", "contract":{"major":1,"minor":6},
            "implementation":"python-process", "origin":{"kind":"in-tree"},
            "entrypoint":"test.media", "worker_group":"legacy",
            "provides":[{"contract":"org.ozma.controller.media","major":1,"minor":0}],
            "requires":[], "resources":[], "events":{"publish":[],"subscribe":[]},
            "dispatch":{"template":{"id":"controller.media","revision":"1"},"instance_key":"singleton"},
            "routes":[
                {"id":"branding.configuration.public","path":"/Branding/Configuration","methods":["GET"],"auth":"none","kind":"http"},
                {"id":"stream","path":"/Videos/{item_id}/stream","methods":["GET"],"auth":"none","kind":"http",
                 "credential":{"kind":"jellyfin_stream","sources":[{"in":"query","name":"api_key"},{"in":"header","name":"x-emby-token"},{"in":"header","name":"authorization"}]}}
            ]
        }
    });
    let mut policy = RoutePolicy::from_value(&json!({
        "unauthenticated":{"media":{}},"credential_routes":{"media":["stream"]}
    }))
    .unwrap();
    let doc = check_admission(input, &policy);
    policy.credential_routes.clear();
    assert_eq!(
        check_route_policy(&doc.manifest, &policy)
            .unwrap_err()
            .to_string(),
        "media: credential route stream is not listed by local policy credential_routes"
    );
}

fn check_deployment_gaps(doc: &ManifestDocument, policy: &RoutePolicy) {
    // check_route_policy skips resolution when egress_profiles is absent.
    let mut missing = Vec::new();
    for lease in &doc.manifest.resources {
        if let Some(profile) = lease.egress.as_ref().and_then(|e| e.profile.as_deref()) {
            assert_eq!(
                resolve_egress(&doc.manifest, lease, policy)
                    .unwrap_err()
                    .to_string(),
                format!(
                    "media: lease {} egress profile {profile} is not defined by local policy",
                    lease.id
                )
            );
            missing.push(profile);
        }
    }
    missing.sort_unstable();
    assert_eq!(
        missing,
        [
            "media-home-assistant",
            "media-jellyfin",
            "media-kodi",
            "media-radarr",
            "media-seerr"
        ]
    );

    let route = "media.offers.offer_id.content-ticket.read";
    assert_eq!(policy.set_cookie["media"], [route]);
    assert!(!policy.set_cookie_names.contains_key("media"));
    let headers = vec![(
        "set-cookie".into(),
        "ozma_media_content=fixture; Secure; HttpOnly; SameSite=Lax; Path=/".into(),
    )];
    assert!(edge_response_headers_at("media", route, headers, policy, false, 0).is_empty());
}

fn candidate_file(variant: &str, name: &str) -> Value {
    let root = PathBuf::from(std::env::var_os("OZMA_MEDIA_REVIEW_DIR").unwrap()).join("candidate");
    strict_parse(&fs::read(root.join(variant).join(name)).unwrap()).unwrap()
}

#[test]
#[ignore = "requires OZMA_MEDIA_REVIEW_DIR containing isolated candidate outputs"]
fn proposed_media_ticket_cookie_policy() {
    const TICKET: &str = "media.offers.offer_id.content-ticket.read";
    const CONTENT: &str = "media.offers.offer_id.content.read";
    for variant in ["capabilities", "opt-in/capabilities"] {
        let original =
            RoutePolicy::from_value(&candidate_file(variant, "local-policy.json")).unwrap();
        assert_eq!(original.set_cookie["media"], [TICKET]);
        assert_eq!(original.set_cookie_insecure["media"], [TICKET]);
        let mut proposed = original.clone();
        assert!(proposed
            .set_cookie_names
            .insert("media".into(), vec!["ozma_media_content".into()])
            .is_none());
        let (doc, _) = signed(candidate_file(variant, "media/manifest.json"));
        check_route_policy(&doc.manifest, &proposed).unwrap();
        let template = &doc.manifest.route(CONTENT).unwrap().path;
        assert_eq!(template, "/api/v1/media/offers/{offer_id}/content");
        let ticket_template = &doc.manifest.route(TICKET).unwrap().path;
        assert_eq!(ticket_template, &format!("{template}-ticket"));
        // controller/api.py quotes the offer ID with safe='' (second case: 'film:42 + café').
        for offer in ["offer-42", "film%3A42%20%2B%20caf%C3%A9"] {
            let request_path = ticket_template.replace("{offer_id}", offer);
            let filter = |policy: &RoutePolicy, route: &str, value: &str, plain_http: bool| {
                edge_response_headers_for_request_at(
                    "media",
                    route,
                    Method::Post,
                    &request_path,
                    vec![("set-cookie".into(), value.to_owned())],
                    policy,
                    plain_http,
                    0,
                )
            };
            let path = template.replace("{offer_id}", offer);
            let plain = format!(
                "ozma_media_content=fixture; HttpOnly; Max-Age=300; Path={path}; SameSite=strict"
            );
            let tls = format!("{plain}; Secure");
            for (value, http) in [(&tls, false), (&plain, true)] {
                assert!(filter(&original, TICKET, value, http).is_empty());
                assert_eq!(
                    filter(&proposed, TICKET, value, http),
                    [("set-cookie".into(), value.clone())]
                );
                assert!(filter(&proposed, CONTENT, value, http).is_empty());
                assert!(filter(
                    &proposed,
                    TICKET,
                    &value.replace("ozma_media_content", "other"),
                    http
                )
                .is_empty());
            }
            for denied in [
                plain,
                tls.replace("; HttpOnly", ""),
                tls.replace("strict", "none"),
                tls.replace(&path, "/"),
                tls.replace(&path, "/api/v1/media/offers/another/content"),
                format!("{tls}; Path=/"),
                format!("{tls}; Domain=example.org"),
            ] {
                assert!(filter(&proposed, TICKET, &denied, false).is_empty());
            }
            assert!(edge_response_headers_at(
                "media",
                TICKET,
                vec![("set-cookie".into(), tls)],
                &proposed,
                false,
                0
            )
            .is_empty());
        }
    }
}

fn compile_policy(config: Option<&Value>, variant: Option<&str>) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(std::env::var_os("PYTHON").unwrap_or_else(|| "python3".into()));
    cmd.current_dir(dir.path()).args([
        "-IB",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/prepare_media_egress.py"
        ),
    ]);
    if let Some(config) = config {
        fs::write(dir.path().join("origins.json"), config.to_string()).unwrap();
        cmd.args(["--config", "origins.json"]);
    } else {
        cmd.arg("--synthetic");
    }
    if let Some(variant) = variant {
        let root = PathBuf::from(std::env::var_os("OZMA_MEDIA_REVIEW_DIR").unwrap());
        cmd.arg("--candidate-policy").arg(
            root.canonicalize()
                .unwrap()
                .join("candidate")
                .join(variant)
                .join("local-policy.json"),
        );
    }
    let output = cmd.output().unwrap();
    assert!(output.status.success(), "media endpoint compiler failed");
    strict_parse(&output.stdout).unwrap()
}

#[test]
#[ignore = "requires OZMA_MEDIA_REVIEW_DIR containing isolated candidate outputs"]
fn proposed_media_egress_profiles() {
    // Pure policy fixtures. No DNS lookup, connection or provider discovery.
    let services = [
        ("jellyfin", 8096),
        ("seerr", 5055),
        ("radarr", 7878),
        ("kodi", 8080),
        ("home-assistant", 8123),
    ];
    let config = json!({
        "OZMA_JELLYFIN_URL":"https://jellyfin.invalid:8096",
        "OZMA_KODI_URL":"https://kodi.invalid:8080",
        "OZMA_HA_URL":"https://home-assistant.invalid:8123",
        "seerr":{"origin":"https://seerr.invalid:5055", "radarr_origin":"https://radarr.invalid:7878"}
    });
    for (protocol, origins) in [("http", None), ("https", Some(&config))] {
        let fragment = compile_policy(origins, None);
        assert_eq!(fragment.as_object().unwrap().len(), 1);
        let profiles = &fragment["egress_profiles"];
        assert_eq!(profiles.as_object().unwrap().len(), services.len());
        for variant in ["capabilities", "opt-in/capabilities"] {
            let mut input = candidate_file(variant, "local-policy.json");
            assert!(input.get("egress_profiles").is_none());
            input["egress_profiles"] = profiles.clone();
            for (service, port) in services {
                assert_eq!(
                    profiles[format!("media-{service}")],
                    json!([{
                        "protocol":protocol, "host":format!("{service}.invalid"), "port":port
                    }])
                );
            }
            let complete = RoutePolicy::from_value(&input).unwrap();
            let (doc, verifier) = signed(candidate_file(variant, "media/manifest.json"));
            let core = legacy::media_abi16_descriptor();
            admit(&doc, &verifier, core.clone(), complete.clone()).unwrap();
            // Also exercise the two proposals together. Do not replace any
            // pre-existing cookie grant from a future candidate.
            let mut combined = complete.clone();
            assert!(combined
                .set_cookie_names
                .insert("media".into(), vec!["ozma_media_content".into()])
                .is_none());
            if origins.is_some() {
                let compiled = compile_policy(origins, Some(variant));
                let mut expected = input.clone();
                expected["set_cookie_names"] = json!({"media":["ozma_media_content"]});
                assert_eq!(compiled, expected);
                combined = RoutePolicy::from_value(&compiled).unwrap();
            }
            admit(&doc, &verifier, core.clone(), combined).unwrap();
            for (service, _) in services {
                let profile = format!("media-{service}");
                let lease = doc
                    .manifest
                    .resources
                    .iter()
                    .find(|l| l.id == service)
                    .unwrap();
                let destinations = resolve_egress(&doc.manifest, lease, &complete).unwrap();
                assert_eq!(json!(destinations), input["egress_profiles"][&profile]);
                let mut incomplete = complete.clone();
                incomplete
                    .egress_profiles
                    .as_mut()
                    .unwrap()
                    .remove(&profile)
                    .unwrap();
                assert_eq!(admit(&doc, &verifier, core.clone(), incomplete).unwrap_err(),
                format!("media: lease {service} egress profile {profile} is not defined by local policy"));
            }
        }
    }
}

#[test]
#[ignore = "requires OZMA_MEDIA_REVIEW_DIR containing isolated candidate outputs"]
fn isolated_media_candidates() {
    for (variant, count) in [("capabilities", 133), ("opt-in/capabilities", 136)] {
        let policy =
            RoutePolicy::from_value(&candidate_file(variant, "local-policy.json")).unwrap();
        let doc = check_admission(candidate_file(variant, "media/manifest.json"), &policy);
        assert_eq!(doc.manifest.routes.len(), count);
        for id in [
            "media.receiver.read",
            "media.receiver.control.write",
            "media.receiver.play.write",
        ] {
            assert_eq!(
                doc.manifest.route(id).is_some(),
                variant.starts_with("opt-in/")
            );
        }
        assert_eq!(policy.credential_routes["media"].len(), 74);
        assert_eq!(policy.unauthenticated["media"].write_routes.len(), 16);
        check_deployment_gaps(&doc, &policy);
        eprintln!("{variant}: {count} routes; generated policy + ABI 1.6 admitted; ABI 1.5 and current policy rejected independently; five unresolved profiles, ticket cookie dropped");
    }
}
