// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::ddsl_import::{ImportStatus, PartialDdslImport};

const SAMPLE: &str = r#"{"name":"demo-uart","description":"register map","registers":[{"name":"CTRL","address":"0x10","width_bits":8,"access":"rw","reset":"0x01","fields":[{"name":"ENABLE","bit_offset":0,"bit_width":1,"access":"rw"}]}]}"#;

#[test]
fn imports_registers_and_fields_as_non_executable() {
    let report = PartialDdslImport::parse(SAMPLE, "demo.ddsl.json").unwrap();
    assert_eq!(report.status, ImportStatus::Partial);
    assert!(!report.completeness.executable);
    assert_eq!(report.device.registers[0].address, Some(0x10));
    assert_eq!(report.device.registers[0].fields[0].bit_width, Some(1));
    assert!(report
        .completeness
        .required_for_execution
        .iter()
        .any(|v| v.contains("bus")));
}

#[test]
fn imports_nested_register_blocks_and_round_trips() {
    let input = r#"{"name":"mcu","peripherals":[{"name":"gpio","regs":[{"id":"DATA","offset":4,"fields":[]}]}]}"#;
    let report = PartialDdslImport::parse(input, "nested.json").unwrap();
    assert_eq!(report.device.registers[0].name, "DATA");
    let encoded = serde_json::to_string(&report).unwrap();
    assert_eq!(
        serde_json::from_str::<PartialDdslImport>(&encoded).unwrap(),
        report
    );
}

#[test]
fn rejects_missing_registers_and_malformed_values() {
    assert!(PartialDdslImport::parse(r#"{"name":"empty"}"#, "x").is_err());
    assert!(PartialDdslImport::parse(r#"{"name":"bad","registers":[1]}"#, "x").is_err());
}

#[test]
fn parses_actual_ddsl_register_syntax() {
    let input = r#"register SYNT {
        address: 0x05,
        reset: 0x42162762,
        fields: fieldset _ {
            size-bytes: 4,
            byte-order: BE,
            field PLL_CP_ISEL 31:29 -> uint,
            field ENABLE 0:0 -> bool,
        }
    }"#;
    let report = PartialDdslImport::parse(input, "synt.ddsl").unwrap();
    assert_eq!(report.source.format, "ddsl");
    assert_eq!(report.device.registers[0].address, Some(5));
    assert_eq!(report.device.registers[0].width_bits, Some(32));
    assert_eq!(report.device.registers[0].fields[0].bit_offset, Some(29));
    assert_eq!(report.device.registers[0].fields[0].bit_width, Some(3));
    assert!(!report.completeness.executable);
}
