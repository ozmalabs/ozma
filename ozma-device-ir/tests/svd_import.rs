// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::svd_import::{ImportStatus, PartialSvdImport};

const SAMPLE: &str = r#"<?xml version="1.0"?>
<device schemaVersion="1.3">
  <name>ExampleMCU</name><version>1.0</version><description>Example &amp; test device</description>
  <addressUnitBits>8</addressUnitBits><width>32</width>
  <peripherals>
    <peripheral derivedFrom="GPIO_BASE">
      <name>GPIOA</name><description>Port A</description><baseAddress>0x40020000</baseAddress>
      <registerProperties><size>32</size><access>read-write</access></registerProperties>
      <registers>
        <register>
          <name>MODER</name><description>Mode register</description><addressOffset>0x00</addressOffset>
          <size>32</size><access>read-write</access><resetValue>0x00000000</resetValue>
          <fields>
            <field><name>MODE0</name><description>Pin mode</description><bitRange>[1:0]</bitRange><access>read-write</access></field>
          </fields>
        </register>
      </registers>
      <interrupt><name>GPIOA</name><value>0</value></interrupt>
    </peripheral>
  </peripherals>
</device>"#;

#[test]
fn imports_registers_as_explicitly_partial_non_executable_data() {
    let imported = PartialSvdImport::parse(SAMPLE, "example.svd").unwrap();
    assert_eq!(imported.format, "ozma-device-partial-import");
    assert_eq!(imported.status, ImportStatus::Partial);
    assert!(!imported.completeness.executable);
    assert_eq!(imported.source.locator, "example.svd");
    assert_eq!(imported.device.name, "ExampleMCU");
    assert_eq!(imported.device.peripherals.len(), 1);
    let peripheral = &imported.device.peripherals[0];
    assert_eq!(peripheral.name, "GPIOA");
    assert_eq!(peripheral.base_address, Some(0x4002_0000));
    let register = &peripheral.registers[0];
    assert_eq!(register.name, "MODER");
    assert_eq!(register.address_offset, Some(0));
    assert_eq!(register.size_bits, Some(32));
    assert_eq!(register.reset_value, Some(0));
    assert_eq!(register.fields[0].bit_offset, Some(0));
    assert_eq!(register.fields[0].bit_width, Some(2));
    assert!(imported
        .completeness
        .required_for_execution
        .iter()
        .any(|item| item.contains("transaction sequences")));
    assert!(imported
        .semantic_loss
        .iter()
        .any(|item| item.contains("derivedFrom")));
    assert!(imported
        .semantic_loss
        .iter()
        .any(|item| item.contains("interrupt")));
    assert!(imported
        .semantic_loss
        .iter()
        .any(|item| item.contains("registerProperties")));
}

#[test]
fn imported_document_round_trips_without_claiming_executable_device_spec() {
    let imported = PartialSvdImport::parse(SAMPLE, "fixture.svd").unwrap();
    let json = serde_json::to_string(&imported).unwrap();
    let decoded: PartialSvdImport = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, imported);
    assert!(serde_json::from_str::<ozma_device_ir::DeviceSpec>(&json).is_err());
}

#[test]
fn rejects_missing_device_name_and_empty_peripheral_set() {
    let xml = "<device><peripherals><peripheral><name>P</name></peripheral></peripherals></device>";
    assert!(PartialSvdImport::parse(xml, "bad.svd")
        .unwrap_err()
        .to_string()
        .contains("missing device/name"));
    let xml = "<device><name>D</name><peripherals/></device>";
    assert!(PartialSvdImport::parse(xml, "bad.svd")
        .unwrap_err()
        .to_string()
        .contains("no peripherals"));
}

#[test]
fn reports_register_arrays_as_unexpanded_semantic_loss() {
    let xml = r#"<device><name>D</name><peripherals><peripheral><name>P</name><baseAddress>0</baseAddress><registers><register dim="4" dimIncrement="4"><name>R</name><addressOffset>0</addressOffset></register></registers></peripheral></peripherals></device>"#;
    let imported = PartialSvdImport::parse(xml, "array.svd").unwrap();
    assert!(imported
        .semantic_loss
        .iter()
        .any(|item| item.contains("arrays")));
}
