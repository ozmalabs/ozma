// SPDX-License-Identifier: AGPL-3.0-only
//! Live mDNS against Python zeroconf 0.154, each test re-executed inside a
//! private network namespace (`unshare -rn`: loopback with multicast, a
//! veth pair for IPv6). Nothing reaches a host interface.
//!
//! * the node feed registers what Python advertises as legacy did, refreshes
//!   the nodes the registry still holds, stops refreshing evicted ones and
//!   removes on a goodbye;
//! * Python browses the signed controller announcement and verifies the
//!   signature with its own code (PyNaCl);
//! * one-shot and continuous browsing of peers Python advertises, without
//!   the core's own announcement;
//! * the announcement waits for the identity key (first start), falls back
//!   to legacy's unsigned name after `key_wait`, and follows a new key;
//! * IPv6: Python on the veth pair sees the announcement's AAAA record over
//!   ff02::fb, and the core resolves a Python IPv6 service.

mod support;

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use ozma_controller_mdns::announce::{self, AdSigner, SERVICE_TYPE};
use ozma_controller_mdns::{AnnounceConfig, BindOptions, Change, MdnsConfig, MdnsService, NodeFeed};
use serde_json::{json, Value};
use support::*;

fn config() -> MdnsConfig {
    MdnsConfig {
        bind: BindOptions { v4: Some(vec![Ipv4Addr::LOCALHOST]), v6: None, port: 5353 },
        requery_interval: Duration::from_secs(2),
        ..Default::default()
    }
}

fn announce_on(addresses: Vec<IpAddr>) -> Option<AnnounceConfig> {
    Some(AnnounceConfig::new(7380, String::new(), addresses))
}

fn node_services(doc: &Value) -> Value {
    Value::Array(
        doc["announcements"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| json!({"type": "_ozma._udp.local.", "instance": a["instance"], "address": a["address"], "port": a["port"], "txt": a["txt"]}))
            .collect(),
    )
}

fn peer(id: &str, port: u16) -> Value {
    json!({"type": SERVICE_TYPE, "instance": format!("{id}.{SERVICE_TYPE}"), "address": "127.0.0.1", "port": port,
           "txt": {"api_port": port.to_string(), "controller_id": id, "version": "1", "mesh_transports": "wg,quic"}})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn node_feed_interop_with_python_zeroconf() {
    if !netns("node_feed_interop_with_python_zeroconf") {
        return;
    }
    let mdns = fixture("mdns.json");
    let mut nodes_py = PyAdvertiser::start(&node_services(&mdns)).await;
    let feed = RecordingFeed::default();
    let svc = MdnsService::start(config(), Some(Arc::new(feed.clone()) as Arc<dyn NodeFeed>), None).await.unwrap();

    // The registrations legacy DiscoveryService built, nothing for the two it ignored.
    let want: Vec<Value> = mdns["legacy_upserts"].as_array().unwrap().clone();
    wait_for("node upserts", 15, || want.iter().all(|w| feed.node(w["id"].as_str().unwrap()).is_some())).await;
    for w in &want {
        assert_eq!(feed.node(w["id"].as_str().unwrap()).as_ref(), Some(w));
    }
    for ignored in ["node-newmajor._ozma._udp.local.", "node-noproto._ozma._udp.local."] {
        assert!(feed.node(ignored).is_none());
    }

    // Requery: held nodes are refreshed each interval; an evicted one is not.
    let full = "node-full._ozma._udp.local.";
    let camera = "node-camera._ozma._udp.local.";
    let count = |id: &str| feed.calls("upsert").iter().filter(|c| c["id"] == id).count();
    let before = count(full);
    feed.evict(camera);
    let camera_before = count(camera);
    tokio::time::sleep(Duration::from_millis(4500)).await;
    assert!(count(full) >= before + 2, "refreshed: {} -> {}", before, count(full));
    assert_eq!(count(camera), camera_before, "an evicted node is not refreshed");

    // Goodbye: removed.
    let removed = mdns["removed_instance"].as_str().unwrap();
    nodes_py.withdraw(removed).await;
    wait_for("node removal", 10, || feed.calls("remove").iter().any(|c| c == removed)).await;
    assert!(feed.node(removed).is_none());
    assert_eq!(Value::Array(feed.calls("remove")), mdns["legacy_removed"]);
    svc.stop().await;
    nodes_py.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_verifies_the_signed_controller_announcement() {
    if !netns("python_verifies_the_signed_controller_announcement") {
        return;
    }
    let key = TestSigner::new(9);
    let mut c = config();
    c.announce = announce_on(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    let svc = MdnsService::start(c, None, Some(key.clone() as Arc<dyn announce::AdSigner>)).await.unwrap();
    let pk = key.pk();
    let id = announce::legacy_controller_id(&pk);
    let instance = format!("{id}.{SERVICE_TYPE}");
    assert_eq!(svc.announcement().unwrap().instance, instance);

    let seen = py_browse(&[SERVICE_TYPE], 3.0).await;
    let ours = seen.get(&instance).unwrap_or_else(|| panic!("{instance} not in {seen:?}"));
    assert_eq!(ours["port"], 7380);
    assert_eq!(ours["server"], format!("{id}.local."));
    assert_eq!(ours["addresses"], json!(["127.0.0.1"]));
    assert_eq!(ours["events"], json!(["Added"]));
    let p = ours["properties"].as_object().unwrap();
    // What legacy peers read (`_resolve_peer`): unchanged.
    for (k, v) in [("api_port", "7380"), ("controller_id", id.as_str()), ("version", "1"), ("mesh_transports", "wg,quic")] {
        assert_eq!(p[k], v, "{k}");
    }
    // Python's own check of the identity signature.
    let sig = &ours["signature"];
    assert_eq!(sig["ok"], true, "{sig}");
    assert_eq!(sig["key_id"], announce::key_id(&pk));
    assert_eq!(sig["id_matches_key"], true);
    assert_eq!(sig["addresses"], json!(["127.0.0.1"]));

    // Withdrawn: Python sees the goodbye.
    svc.stop().await;
    let seen = py_browse(&[SERVICE_TYPE], 2.0).await;
    assert!(!seen.contains_key(&instance), "{seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browse_and_watch_peers_without_the_own_announcement() {
    if !netns("browse_and_watch_peers_without_the_own_announcement") {
        return;
    }
    let mut c = config();
    c.announce = announce_on(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    let svc = MdnsService::start(c, None, Some(TestSigner::new(1) as Arc<dyn announce::AdSigner>)).await.unwrap();
    let mut peers = PyAdvertiser::start(&json!([peer("peer-a", 7381), peer("peer-b", 7382)])).await;

    let found = svc.browse(SERVICE_TYPE, Duration::from_secs(2)).await;
    let mut ids: Vec<String> = found.iter().map(|r| r.instance.clone()).collect();
    ids.sort();
    assert_eq!(ids, [format!("peer-a.{SERVICE_TYPE}"), format!("peer-b.{SERVICE_TYPE}")]);
    let a = ozma_controller_mdns::service_json(found.iter().find(|r| r.instance.starts_with("peer-a")).unwrap());
    assert_eq!(Value::Object(a), json!({"instance": format!("peer-a.{SERVICE_TYPE}"), "host": "peer-a.local.", "port": 7381,
        "addresses": ["127.0.0.1"], "txt": {"api_port": "7381", "controller_id": "peer-a", "version": "1", "mesh_transports": "wg,quic"}}));

    // Continuous: what is there now, then the goodbye.
    let mut rx = svc.changes();
    svc.set_watched(&BTreeSet::from([SERVICE_TYPE.to_string()]));
    let mut added = BTreeSet::new();
    while added.len() < 2 {
        let ch = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("added").unwrap();
        assert_eq!(ch.change, Change::Added);
        assert!(ch.service.is_some());
        assert!(!ch.instance.contains(' '), "the own announcement is left out: {}", ch.instance);
        added.insert(ch.instance);
    }
    peers.withdraw(&format!("peer-b.{SERVICE_TYPE}")).await;
    let ch = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("removed").unwrap();
    assert_eq!((ch.change.clone(), ch.instance.as_str(), ch.service.is_none()), (Change::Removed, format!("peer-b.{SERVICE_TYPE}").as_str(), true));
    let j = ch.to_json();
    assert_eq!(Value::Object(j), json!({"service_type": SERVICE_TYPE, "instance": format!("peer-b.{SERVICE_TYPE}"), "change": "removed"}));
    svc.set_watched(&BTreeSet::new());
    assert!(svc.watched().is_empty());
    svc.stop().await;
    peers.stop().await;
}

fn index_of(name: &str) -> u32 {
    let c = std::ffi::CString::new(name).unwrap();
    // SAFETY: a NUL-terminated name; if_nametoindex only reads it.
    let i = unsafe { libc::if_nametoindex(c.as_ptr()) };
    assert_ne!(i, 0, "no interface {name}");
    i
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ipv6_announcement_and_resolution_on_a_veth_pair() {
    if !netns("ipv6_announcement_and_resolution_on_a_veth_pair") {
        return;
    }
    let ours: Ipv6Addr = "fd00:5353::1".parse().unwrap();
    // IPv6 only, on mv0: whatever Python sees came over ff02::fb.
    let c = MdnsConfig {
        bind: BindOptions { v4: None, v6: Some(vec![index_of("mv0")]), port: 5353 },
        announce: announce_on(vec![IpAddr::V6(ours)]),
        ..Default::default()
    };
    let key = TestSigner::new(6);
    let svc = MdnsService::start(c, None, Some(key.clone() as Arc<dyn announce::AdSigner>)).await.unwrap();
    assert_eq!(svc.engine().v4_interfaces(), &[] as &[Ipv4Addr]);
    let id = announce::legacy_controller_id(&key.pk());
    let instance = format!("{id}.{SERVICE_TYPE}");

    let on_mv1 = json!(["fd00:5353::2"]);
    let seen = py_browse_on(&[SERVICE_TYPE], 3.0, &on_mv1).await;
    let got = seen.get(&instance).unwrap_or_else(|| panic!("{instance} not in {seen:?}"));
    assert_eq!(got["addresses"], json!(["fd00:5353::1"]));
    assert_eq!(got["signature"]["ok"], true);
    assert_eq!(got["signature"]["addresses"], json!(["fd00:5353::1"]));

    // A Python IPv6 service, resolved to its AAAA address.
    let mut s = peer("peer-v6", 7390);
    s["addresses"] = json!(["fd00:5353::2"]);
    let py = PyAdvertiser::start_on(&json!([s]), &on_mv1).await;
    let found = svc.browse(SERVICE_TYPE, Duration::from_secs(2)).await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].addresses, vec![IpAddr::V6("fd00:5353::2".parse().unwrap())]);
    svc.stop().await;
    py.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announcement_waits_for_the_identity_key_and_follows_a_new_one() {
    if !netns("announcement_waits_for_the_identity_key_and_follows_a_new_one") {
        return;
    }
    let late = Arc::new(LateSigner::default());
    let mut c = config();
    let mut a = AnnounceConfig::new(7380, String::new(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    a.key_wait = Duration::from_secs(3);
    c.announce = Some(a);
    let svc = MdnsService::start(c, None, Some(late.clone() as Arc<dyn announce::AdSigner>)).await.unwrap();
    // No key yet, within key_wait: nothing announced.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(svc.announcement().is_none());
    assert!(py_browse(&[SERVICE_TYPE], 1.0).await.is_empty());
    // After key_wait: legacy's unsigned fallback.
    wait_for("fallback announcement", 10, || svc.announcement().is_some()).await;
    let fallback = svc.announcement().unwrap();
    assert_eq!(fallback.instance, format!("{}.{SERVICE_TYPE}", announce::FALLBACK_ID));
    assert!(announce::verify(&fallback.instance, &fallback.host, fallback.port, &fallback.txt).unwrap().is_none());
    // The key appears (main.py created it): signed, under its legacy ID; the fallback is withdrawn.
    late.set(21);
    let first = announce::legacy_controller_id(&late.public_key().unwrap());
    wait_for("signed announcement", 10, || svc.announcement().is_some_and(|s| s.instance.starts_with(&first))).await;
    let seen = py_browse(&[SERVICE_TYPE], 3.0).await;
    let names: Vec<&String> = seen.keys().collect();
    assert_eq!(names, [&format!("{first}.{SERVICE_TYPE}")], "{seen:?}");
    assert_eq!(seen[&format!("{first}.{SERVICE_TYPE}")]["signature"]["ok"], true);
    // A new key (restored identity): the announcement follows it.
    late.set(22);
    let second = announce::legacy_controller_id(&late.public_key().unwrap());
    wait_for("re-announcement", 10, || svc.announcement().is_some_and(|s| s.instance.starts_with(&second))).await;
    let seen = py_browse(&[SERVICE_TYPE], 3.0).await;
    let names: Vec<&String> = seen.keys().collect();
    assert_eq!(names, [&format!("{second}.{SERVICE_TYPE}")], "{seen:?}");
    assert_eq!(seen[&format!("{second}.{SERVICE_TYPE}")]["signature"]["key_id"], announce::key_id(&late.public_key().unwrap()));
    svc.stop().await;
}
