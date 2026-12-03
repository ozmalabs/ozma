// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::{
    compile, decode_artifact, Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, DeviceSpec,
    Value,
};

struct Transcript(Option<Vec<u8>>);
impl DeviceIo for Transcript {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        assert_eq!(binding.id, "uart0");
        assert!(matches!(binding.bus, Bus::Uart { .. }));
        assert_eq!(
            action,
            BusAction::UartReadFrame {
                sync_prefix: vec![0x42, 0x4d],
                frame_length: 4,
                max_scan_bytes: 8,
                timeout_ms: 50,
            }
        );
        Ok(Some(Value::Bytes(self.0.take().unwrap())))
    }
    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        assert_eq!(milliseconds, 0);
        Ok(())
    }
}

fn spec() -> DeviceSpec {
    serde_json::from_str(r#"{
      "ir_version":1,"id":"uart-frame-test","name":"UART frame test",
      "provenance":{"source":"test"},
      "buses":[{"id":"uart0","kind":"uart","interface":"uart0","baud":9600,"data_bits":8,"parity":"none","stop_bits":1}],
      "program":{"init":[],"sample":[{"op":"uart_read_frame","bus":"uart0","sync_prefix":[66,77],"frame_length":4,"max_scan_bytes":8,"timeout_ms":50,"into":"frame"},{"op":"emit","output":"frame","value":{"fn":"bytes_int","value":{"fn":"var","name":"frame"},"offset":2,"width":2,"endian":"big","signed":false}}],"controls":{}},
      "outputs":[{"id":"frame","kind":"sensor","unit":"raw","provenance":{"source":"test","references":[{"locator":"test frame bytes","confidence":"inferred"}]}}],
      "limits":{"max_steps":4,"max_total_delay_ms":0,"max_transfer_bytes":12,"max_repeat_count":1,"max_variables":4}
    }"#).unwrap()
}

#[test]
fn uart_frame_operation_compiles_and_captures_exact_frame() {
    let artifact = decode_artifact(&compile(&spec()).unwrap()).unwrap();
    assert_eq!(artifact.runtime_abi, ozma_device_ir::DEVICE_RUNTIME_ABI);
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    instance.initialize(&mut Transcript(None)).unwrap();
    let result = instance
        .sample(&mut Transcript(Some(vec![0x42, 0x4d, 0, 0x1c])))
        .unwrap();
    assert_eq!(result.values.get("frame"), Some(&Value::Integer(28)));
}

#[test]
fn uart_frame_rejects_empty_or_oversized_prefix_and_excess_scan() {
    for (key, value) in [
        ("sync_prefix", "[]"),
        ("sync_prefix", "[1,2,3,4,5]"),
        ("max_scan_bytes", "0"),
        ("max_scan_bytes", "65537"),
    ] {
        let mut value_spec = serde_json::to_value(spec()).unwrap();
        value_spec["program"]["sample"][0][key] = serde_json::from_str(value).unwrap();
        let bad: DeviceSpec = serde_json::from_value(value_spec).unwrap();
        assert!(compile(&bad).is_err(), "accepted invalid {key}={value}");
    }
    let mut too_small = serde_json::to_value(spec()).unwrap();
    too_small["limits"]["max_transfer_bytes"] = 11.into();
    let too_small: DeviceSpec = serde_json::from_value(too_small).unwrap();
    assert!(
        compile(&too_small).is_err(),
        "scan plus frame must count against transfer budget"
    );
}
