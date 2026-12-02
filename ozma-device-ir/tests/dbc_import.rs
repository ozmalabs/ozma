// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::dbc_import::{DbcByteOrder, ImportStatus, PartialDbcImport};

const SAMPLE: &str = r#"VERSION "1.0"
NS_ :
    NS_DESC_
BS_:
BU_: ECU1 ECU2
BO_ 256 VehicleStatus: 8 ECU1
 SG_ Speed : 0|16@1+ (0.01,0) [0|250] "km/h" ECU2
 SG_ State M : 16|2@1+ (1,0) [0|3] "" ECU2
VAL_ 256 State 0 "Off" 1 "Ready" 2 "Run";
CM_ BO_ 256 "Vehicle status frame";
CM_ SG_ 256 Speed "Wheel speed";
"#;

#[test]
fn imports_frame_and_signal_mapping_as_non_executable_data() {
    let imported = PartialDbcImport::parse(SAMPLE, "vehicle.dbc").unwrap();
    assert_eq!(imported.format, "ozma-device-partial-import");
    assert_eq!(imported.status, ImportStatus::Partial);
    assert!(!imported.completeness.executable);
    assert_eq!(imported.source.format, "DBC");
    assert_eq!(imported.device.version.as_deref(), Some("1.0"));
    assert_eq!(imported.device.baudrate, None);
    assert_eq!(imported.device.nodes, ["ECU1", "ECU2"]);
    let message = &imported.device.messages[0];
    assert_eq!(message.id, 256);
    assert!(!message.extended);
    assert_eq!(message.length, 8);
    assert_eq!(message.signals[0].byte_order, DbcByteOrder::LittleEndian);
    assert_eq!(message.signals[0].factor, 0.01);
    assert_eq!(message.signals[0].unit.as_deref(), Some("km/h"));
    assert_eq!(message.signals[1].multiplexer.as_deref(), Some("M"));
    assert_eq!(imported.device.value_tables[0].values[1].label, "Ready");
    assert_eq!(imported.device.comments.len(), 2);
    assert!(imported
        .completeness
        .required_for_execution
        .iter()
        .any(|item| item.contains("physical CAN bus")));
    assert!(imported
        .semantic_loss
        .iter()
        .any(|item| item.contains("multiplexing")));
}

#[test]
fn round_trip_does_not_deserialize_as_device_spec() {
    let imported = PartialDbcImport::parse(SAMPLE, "fixture.dbc").unwrap();
    let json = serde_json::to_string(&imported).unwrap();
    let decoded: PartialDbcImport = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, imported);
    assert!(serde_json::from_str::<ozma_device_ir::DeviceSpec>(&json).is_err());
}

#[test]
fn reports_unsupported_dbc_features_and_rejects_unbounded_input() {
    let input = "VERSION \"1\"\nBA_DEF_ BO_ \"GenMsgCycleTime\" INT 0 1000;\nBO_ 1 Frame: 1 ECU\n SG_ Value : 0|8@1+ (1,0) [0|255] \"\" ECU;\n";
    let imported = PartialDbcImport::parse(input, "attrs.dbc").unwrap();
    assert!(imported
        .semantic_loss
        .iter()
        .any(|item| item.contains("BA_DEF_")));

    let too_large = "x".repeat(1_048_577);
    assert!(PartialDbcImport::parse(&too_large, "large.dbc")
        .unwrap_err()
        .to_string()
        .contains("exceeds"));
}

#[test]
fn rejects_signals_outside_message_and_missing_messages() {
    let no_messages = "VERSION \"1\"\nBU_: ECU\n";
    assert!(PartialDbcImport::parse(no_messages, "empty.dbc")
        .unwrap_err()
        .to_string()
        .contains("no messages"));
    let outside = "SG_ Value : 0|8@1+ (1,0) [0|255] \"\" ECU;";
    assert!(PartialDbcImport::parse(outside, "bad.dbc")
        .unwrap_err()
        .to_string()
        .contains("outside a message"));
}
