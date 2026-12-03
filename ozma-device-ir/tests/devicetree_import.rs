// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::devicetree_import::{ImportStatus, PartialDeviceTreeImport};

const SAMPLE: &str = include_str!("fixtures/devicetree/sensor-board.dts");

#[test]
fn imports_topology_and_sensor_wiring_as_non_executable_data() {
    let imported = PartialDeviceTreeImport::parse(SAMPLE, "sensor-board.dts").unwrap();
    assert_eq!(imported.format, "ozma-device-partial-import");
    assert_eq!(imported.status, ImportStatus::Partial);
    assert!(!imported.completeness.executable);
    assert_eq!(imported.source.format, "DTS");
    assert_eq!(imported.device.model.as_deref(), Some("Ozma Sensor Board"));
    assert_eq!(imported.device.compatible[0], "ozma,sensor-board");

    let sensor = imported
        .device
        .nodes
        .iter()
        .find(|node| node.path == "/i2c@40000000/sht31@44")
        .unwrap();
    assert_eq!(sensor.compatible, ["sensirion,sht31"]);
    assert_eq!(sensor.parent_address_cells, Some(1));
    assert_eq!(sensor.parent_size_cells, Some(0));
    assert_eq!(sensor.reg[0].address, Some(0x44));
    assert_eq!(sensor.gpios[0].controller, "gpio1");
    assert_eq!(sensor.gpios[0].args, ["6", "1"]);
    assert_eq!(sensor.interrupts[0].args, ["5", "8"]);
    assert_eq!(sensor.supplies[0].target, "reg_3v3");
    assert!(imported
        .completeness
        .required_for_execution
        .iter()
        .any(|entry| entry.contains("protocol")));
    assert!(imported
        .semantic_loss
        .iter()
        .any(|entry| entry.contains("GPIO")));
}

#[test]
fn preserves_phandle_references_and_round_trips() {
    let imported = PartialDeviceTreeImport::parse(SAMPLE, "fixture.dts").unwrap();
    let sensor = imported
        .device
        .nodes
        .iter()
        .find(|node| node.name == "sht31@44")
        .unwrap();
    assert!(sensor
        .references
        .iter()
        .any(|reference| { reference.property == "vdd-supply" && reference.target == "reg_3v3" }));
    let json = serde_json::to_string(&imported).unwrap();
    let decoded: PartialDeviceTreeImport = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, imported);
}

#[test]
fn rejects_unbounded_input_and_malformed_structure() {
    let too_large = "x".repeat(1_048_577);
    assert!(PartialDeviceTreeImport::parse(&too_large, "large.dts").is_err());
    assert!(PartialDeviceTreeImport::parse("/ { broken = <1>;", "bad.dts").is_err());
}
