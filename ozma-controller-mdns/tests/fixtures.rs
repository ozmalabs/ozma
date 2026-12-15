// SPDX-License-Identifier: AGPL-3.0-only
//! Against Python zeroconf 0.154 captures (`fixtures/mdns.json`, from
//! R-discovery's `capture.py`), without sockets:
//!
//! * the packets zeroconf produced decode to the records zeroconf decodes;
//! * node announcements become the registrations legacy
//!   `DiscoveryService._resolve_and_add` built (and the two legacy ignores);
//! * this controller's unsigned announcement has zeroconf's record set and
//!   TTLs, and the signed one adds the identity entries after legacy's TXT.

mod support;

use std::net::{IpAddr, Ipv4Addr};

use ozma_controller_mdns::announce::{self, Announcement};
use ozma_controller_mdns::cache::Resolved;
use ozma_controller_mdns::dns::{Message, RData, Record};
use ozma_controller_mdns::nodes;
use serde_json::{json, Value};
use support::*;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

/// A record in the capture's form (`record_of` in capture.py).
fn record_json(r: &Record) -> Value {
    let data = match &r.data {
        RData::A(a) => json!({"address": a.to_string()}),
        RData::Aaaa(a) => json!({"address": a.to_string()}),
        RData::Ptr(n) => json!({"alias": n}),
        RData::Srv { priority, weight, port, target } => json!({"priority": priority, "weight": weight, "port": port, "server": target}),
        RData::Txt(t) => json!({"text_hex": hex(&Record::txt_bytes(t))}),
        RData::Nsec { next, types } => {
            let mut t = types.clone();
            t.sort();
            json!({"next_name": next, "rdtypes": t})
        }
        RData::Other(_) => Value::Null,
    };
    let mut v = json!({"name": r.name, "type": r.rtype, "class": r.class, "unique": r.unique, "ttl": r.ttl});
    if !data.is_null() {
        v["data"] = data;
    }
    v
}

fn resolved_from(msg: &Message, instance: &str) -> Resolved {
    let mut r = Resolved { instance: instance.into(), port: 0, target: String::new(), txt: Vec::new(), addresses: Vec::new() };
    for rec in msg.records() {
        match &rec.data {
            RData::Srv { port, target, .. } if rec.name == instance => {
                r.port = *port;
                r.target = target.clone();
            }
            RData::Txt(t) if rec.name == instance => r.txt = t.clone(),
            _ => {}
        }
    }
    for rec in msg.records() {
        if let RData::A(a) = rec.data {
            if rec.name == r.target {
                r.addresses.push(a.into());
            }
        }
    }
    r
}

#[test]
fn zeroconf_packets_decode_and_register_as_legacy() {
    let doc = fixture("mdns.json");
    let upserts = doc["legacy_upserts"].as_array().unwrap();
    let mut registered = 0;
    for a in doc["announcements"].as_array().unwrap() {
        let instance = a["instance"].as_str().unwrap();
        for (which, ttl0) in [("packets", false), ("goodbye", true)] {
            for p in a[which].as_array().unwrap() {
                let msg = Message::decode(&unhex(p["hex"].as_str().unwrap())).unwrap();
                assert_eq!(u64::from(msg.flags), p["flags"].as_u64().unwrap());
                let got: Vec<Value> = msg.records().map(record_json).collect();
                assert_eq!(sorted(got), sorted(p["answers"].as_array().unwrap().clone()), "{instance} {which}");
                if ttl0 {
                    assert!(msg.records().all(|r| r.ttl == 0));
                }
            }
        }
        let msg = Message::decode(&unhex(a["packets"][0]["hex"].as_str().unwrap())).unwrap();
        let reg = nodes::registration(&resolved_from(&msg, instance), 7331);
        match upserts.iter().find(|u| u["id"] == instance) {
            Some(want) => {
                assert_eq!(&reg.unwrap(), want, "{instance}");
                registered += 1;
            }
            None => assert!(reg.is_err(), "{instance} is ignored by legacy: {reg:?}"),
        }
    }
    assert_eq!(registered, upserts.len());
    for q in doc["queries"].as_array().unwrap() {
        let msg = Message::decode(&unhex(q["packets"][0]["hex"].as_str().unwrap())).unwrap();
        assert!(!msg.is_response());
        let got: Vec<Value> = msg.questions.iter().map(|x| json!({"name": x.name, "type": x.qtype, "class": x.class, "unicast": x.unicast})).collect();
        assert_eq!(Value::Array(got), q["packets"][0]["questions"]);
        let ours = Message::query(msg.questions.clone()).encode();
        assert_eq!(Message::decode(&ours).unwrap().questions, msg.questions);
    }
}

#[test]
fn controller_announcement_has_zeroconfs_records() {
    let doc = fixture("mdns.json");
    let a = Announcement {
        controller_id: "fixture-ctrl".into(),
        api_port: 7380,
        api_origin: String::new(),
        addresses: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
    };
    assert_eq!(a.instance(), doc["controller"]["instance"].as_str().unwrap());
    let svc = a.service(None, 0).unwrap();
    for (which, ttl) in [("packets", None), ("goodbye", Some(0))] {
        let bytes = Message::response(svc.records(ttl).all(), Vec::new()).encode();
        let msg = Message::decode(&bytes).unwrap();
        let got: Vec<Value> = msg.records().map(record_json).collect();
        // zeroconf's record order within a packet is not stable: compare as sets.
        assert_eq!(sorted(got), sorted(doc["controller"][which][0]["answers"].as_array().unwrap().clone()), "{which}");
    }
    // Signed: legacy's four TXT entries first, then the identity entries.
    let key = TestSigner::new(3);
    let id = announce::legacy_controller_id(&key.0.verifying_key().to_bytes());
    let signed = Announcement { controller_id: id.clone(), ..a }.service(Some(key.as_ref()), 1_700_000_000).unwrap();
    let txt: Vec<String> = signed.txt.iter().map(|t| String::from_utf8(t.clone()).unwrap()).collect();
    assert_eq!(&txt[..4], ["api_port=7380", format!("controller_id={id}").as_str(), "version=1", "mesh_transports=wg,quic"]);
    let keys: Vec<&str> = txt[4..].iter().map(|t| t.split('=').next().unwrap()).collect();
    assert_eq!(keys, ["id_key", "id_kid", "id_ts", "id_addrs", "id_sig"]);
    assert!(txt.iter().all(|t| t.len() <= 255));
    let v = announce::verify(&signed.instance, &signed.host, signed.port, &signed.txt).unwrap().unwrap();
    assert!(v.id_matches_key);
    assert_eq!(v.signed_at, 1_700_000_000);
}
