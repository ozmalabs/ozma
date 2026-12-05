// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::trace_import::{ImportStatus, PartialTraceImport, MAX_TRACE_BYTES};
use ozma_device_ir::{validate, Bus, DeviceSpec, Program, Provenance, Step, ValidationLimits};
use std::process::{Command, Stdio};

const FIXTURE: &str = include_str!("fixtures/trace/synthetic-camera.trace.json");

fn import() -> PartialTraceImport {
    PartialTraceImport::parse(FIXTURE.as_bytes(), "synthetic-camera.trace.json").unwrap()
}

#[test]
fn imports_observed_behaviour_as_non_executable_candidates() {
    let report = import();
    assert_eq!(report.format, "ozma-device-partial-import");
    assert_eq!(report.status, ImportStatus::Partial);
    assert!(!report.completeness.executable);
    assert_eq!(report.source.format, "ozma-behaviour-trace");
    assert_eq!(report.source.target, "synthetic-ptz-camera");

    let ids: Vec<_> = report
        .device
        .bindings
        .iter()
        .map(|b| b.binding.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "gpio-gpiochip0-12",
            "gpio-gpiochip0-7",
            "gpio-gpiochip1-3",
            "i2c0-37",
            "pwm-pwmchip0-pwm1"
        ]
    );
    let i2c = report
        .device
        .bindings
        .iter()
        .find(|b| b.binding.id == "i2c0-37")
        .unwrap();
    assert_eq!(i2c.observed_adapter, Some(0));
    assert_eq!(i2c.event_count, 2);
    assert_eq!(
        i2c.binding.bus,
        Bus::I2c {
            address: 0x37,
            ten_bit: false
        }
    );

    let labels: Vec<_> = report
        .device
        .phases
        .iter()
        .map(|p| p.label.as_str())
        .collect();
    assert_eq!(labels, ["start", "night_mode", "pan_left"]);

    let start = &report.device.phases[0];
    assert_eq!(
        start.steps,
        [
            Step::GpioSet {
                bus: "gpio-gpiochip0-12".into(),
                value: false
            },
            Step::Delay { milliseconds: 10 },
            Step::GpioSet {
                bus: "gpio-gpiochip0-12".into(),
                value: true
            },
            Step::Delay { milliseconds: 5 },
            Step::WriteRead {
                bus: "i2c0-37".into(),
                write: vec![0xf0],
                read_length: 2,
                into: "r1".into()
            },
            // 200 µs is below the delay threshold and is treated as noise.
            Step::Write {
                bus: "i2c0-37".into(),
                data: vec![0xfe, 0x00]
            },
        ]
    );
    assert_eq!(start.observed_reads["r1"], [0x23, 0x75]);
    assert_eq!(start.mmio_events, 3);
    assert_eq!(start.steps.len(), 6);

    let pan = &report.device.phases[2];
    assert_eq!(
        pan.steps,
        [
            Step::PwmSet {
                bus: "pwm-pwmchip0-pwm1".into(),
                frequency_hz: 1000,
                duty_permille: 250
            },
            Step::Delay { milliseconds: 500 },
            Step::PwmSet {
                bus: "pwm-pwmchip0-pwm1".into(),
                frequency_hz: 1000,
                duty_permille: 0
            },
        ]
    );

    assert_eq!(report.device.unmapped_mmio.len(), 2);
    assert_eq!(report.device.unmapped_mmio[0].writes, 2);
    assert_eq!(report.device.unmapped_mmio[0].written_values, [1]);
    assert_eq!(report.device.unmapped_mmio[1].reads, 1);
    assert_eq!(report.device.observations.len(), 11);
    assert_eq!(report.device.observations[0].kind, "gpio");
    assert_eq!(report.device.observations[2].value, "write=f0,read=2375");
    assert_eq!(report.device.observations[2].t_us, 15_000);
    assert!(report
        .semantic_loss
        .iter()
        .any(|loss| loss.contains("Memory-mapped register")));
}

#[test]
fn candidates_pass_device_ir_validation_once_assembled_by_a_reviewer() {
    // The report is not a DeviceSpec, but its bindings and steps use the
    // Device IR model, so a reviewer can assemble them without translation.
    let report = import();
    let mut controls = std::collections::BTreeMap::new();
    for phase in &report.device.phases[1..] {
        controls.insert(
            phase.label.clone(),
            ozma_device_ir::Control::Steps(phase.steps.clone()),
        );
    }
    let spec = DeviceSpec {
        ir_version: 1,
        id: "synthetic-ptz-camera".into(),
        name: "Synthetic PTZ camera".into(),
        provenance: Provenance {
            source: report.source.locator.clone(),
            revision: None,
            references: vec![],
        },
        buses: report
            .device
            .bindings
            .iter()
            .map(|b| b.binding.clone())
            .collect(),
        program: Program {
            init: report.device.phases[0].steps.clone(),
            sample: vec![],
            controls,
        },
        planning: Default::default(),
        firmware: Default::default(),
        evidence: vec![],
        outputs: vec![],
        limits: Default::default(),
    };
    validate(&spec, ValidationLimits::default()).unwrap();
}

#[test]
fn report_round_trips_and_is_not_a_device_spec() {
    let report = import();
    let json = serde_json::to_string(&report).unwrap();
    let decoded: PartialTraceImport = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, report);
    assert!(serde_json::from_str::<DeviceSpec>(&json).is_err());
}

#[test]
fn rejects_malformed_and_unbounded_traces() {
    let event = |e: &str| {
        format!(
            r#"{{"format":"ozma-behaviour-trace","format_version":1,"capture":{{"target":"t","method":"m"}},"events":[{e}]}}"#
        )
    };
    let cases = [
        event(r#"{"kind":"i2c","t_us":0,"adapter":0,"address":200,"write":[1]}"#),
        event(r#"{"kind":"i2c","t_us":0,"adapter":0,"address":16}"#),
        event(r#"{"kind":"gpio","t_us":0,"chip":"../x","line":1,"op":"set","value":true}"#),
        event(r#"{"kind":"pwm","t_us":0,"device":"p","channel":"c","period_ns":0,"duty_ns":0}"#),
        event(r#"{"kind":"pwm","t_us":0,"device":"p","channel":"c","period_ns":10,"duty_ns":11}"#),
        event(r#"{"kind":"mmio","t_us":0,"address":0,"width_bits":12,"op":"read","value":0}"#),
        event(r#"{"kind":"marker","t_us":0,"label":"has space"}"#),
        event(
            r#"{"kind":"marker","t_us":5,"label":"a"},{"kind":"marker","t_us":4,"label":"b"}"#,
        ),
        event(
            r#"{"kind":"marker","t_us":0,"label":"a"},{"kind":"marker","t_us":86400000001,"label":"b"}"#,
        ),
        event(r#"{"kind":"spi","t_us":0}"#),
        event(""),
        r#"{"format":"other","format_version":1,"capture":{"target":"t","method":"m"},"events":[]}"#
            .into(),
        r#"{"format":"ozma-behaviour-trace","format_version":2,"capture":{"target":"t","method":"m"},"events":[]}"#
            .into(),
        r#"{"format":"ozma-behaviour-trace","format_version":1,"capture":{"target":" ","method":"m"},"events":[{"kind":"marker","t_us":0,"label":"a"}]}"#
            .into(),
    ];
    for case in cases {
        assert!(
            PartialTraceImport::parse(case.as_bytes(), "case").is_err(),
            "accepted {case}"
        );
    }
    assert!(PartialTraceImport::parse(&vec![b' '; MAX_TRACE_BYTES + 1], "big").is_err());
}

#[test]
fn oversized_candidate_lowering_stops_but_preserves_raw_events() {
    let mut events = Vec::new();
    for t_us in 0..130u64 {
        events.push(serde_json::json!({
            "kind": "i2c", "t_us": t_us, "adapter": 0, "address": 32,
            "read": [t_us as u8]
        }));
    }
    let input = serde_json::json!({
        "format": "ozma-behaviour-trace",
        "format_version": 1,
        "capture": {"target": "large-test", "method": "synthetic"},
        "events": events
    });
    let bytes = serde_json::to_vec(&input).unwrap();
    let report = PartialTraceImport::parse(&bytes, "generated-overflow.json").unwrap();
    assert!(!report.completeness.executable);
    assert!(report
        .semantic_loss
        .iter()
        .any(|loss| loss.contains("read variables")));
    let steps: usize = report
        .device
        .phases
        .iter()
        .map(|phase| phase.steps.len())
        .sum();
    assert!(steps <= 4_096);
    assert!(report.device.observations.len() >= 130);
}

#[test]
fn step_limit_stops_candidate_lowering_and_keeps_remaining_markers() {
    let mut events = Vec::new();
    for t_us in 0..4_110u64 {
        events.push(serde_json::json!({
            "kind": "gpio", "t_us": t_us, "chip": "gpiochip0",
            "line": 1, "op": "set", "value": t_us % 2 == 0
        }));
    }
    events.push(serde_json::json!({"kind":"marker","t_us":4_111,"label":"after_limit"}));
    let input = serde_json::json!({
        "format": "ozma-behaviour-trace", "format_version": 1,
        "capture": {"target":"large-steps", "method":"synthetic"}, "events":events
    });
    let report =
        PartialTraceImport::parse(&serde_json::to_vec(&input).unwrap(), "step-cap.json").unwrap();
    assert!(!report.completeness.executable);
    assert!(report
        .semantic_loss
        .iter()
        .any(|loss| loss.contains("4096 steps")));
    assert_eq!(report.device.phases.len(), 1);
    assert!(report.device.observations.len() > 4_000);
}

#[test]
fn lowering_cap_does_not_hide_invalid_later_event() {
    let mut events = Vec::new();
    for t_us in 0..4_100u64 {
        events.push(serde_json::json!({
            "kind": "gpio", "t_us": t_us, "chip": "gpiochip0",
            "line": 1, "op": "set", "value": true
        }));
    }
    events.push(serde_json::json!({
        "kind": "gpio", "t_us": 4_101, "chip": "../invalid",
        "line": 1, "op": "set", "value": true
    }));
    let input = serde_json::json!({
        "format": "ozma-behaviour-trace", "format_version": 1,
        "capture": {"target":"invalid-tail", "method":"synthetic"}, "events":events
    });
    assert!(
        PartialTraceImport::parse(&serde_json::to_vec(&input).unwrap(), "invalid-tail.json")
            .is_err()
    );
}

#[test]
fn cli_emits_partial_report_from_stdin() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ozma-device-import-trace"))
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), FIXTURE.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["source"]["format"], "ozma-behaviour-trace");
    assert_eq!(report["completeness"]["executable"], false);
}
