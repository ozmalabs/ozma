// SPDX-License-Identifier: AGPL-3.0-only

use ozma_controller::config::CoreConfig;

#[test]
fn host_routes_policy_is_loaded_and_defaults_empty() {
    let config = CoreConfig::parse(
        br#"{"host_routes":{"network-services":["panel.example.test","*.apps.example.test"]}}"#,
    )
    .unwrap();
    assert_eq!(
        config.host_routes["network-services"],
        ["panel.example.test", "*.apps.example.test"]
    );
    assert!(CoreConfig::parse(br#"{}"#).unwrap().host_routes.is_empty());
    assert!(CoreConfig::parse(br#"{"host_routes":{"network-services":"panel.example.test"}}"#).is_err());
}
