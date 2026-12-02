use ozma_device_ir::{Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, TypecField, Value};

struct FixtureIo(Vec<TypecField>);

impl DeviceIo for FixtureIo {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        assert!(matches!(binding.bus, Bus::Typec {}));
        let BusAction::TypecRead { field } = action else {
            panic!("expected typed Type-C read")
        };
        self.0.push(field);
        Ok(Some(match field {
            TypecField::Connected => Value::Boolean(true),
            TypecField::PowerRole => Value::Integer(1),
            TypecField::DataRole => Value::Integer(1),
        }))
    }

    fn delay_ms(&mut self, _: u32) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn reviewed_typec_artifact_executes_the_declared_typed_reads() {
    let spec: ozma_device_ir::DeviceSpec = serde_json::from_str(include_str!(
        "../../examples/device/linux-typec-port.device.json"
    ))
    .unwrap();
    let artifact =
        ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
    let mut instance = DeviceInstance::new(&artifact.spec).unwrap();
    let mut io = FixtureIo(Vec::new());
    instance.initialize(&mut io).unwrap();
    let result = instance.sample(&mut io).unwrap();

    assert_eq!(
        io.0,
        vec![
            TypecField::Connected,
            TypecField::PowerRole,
            TypecField::DataRole
        ]
    );
    assert_eq!(result.values["connected"], Value::Boolean(true));
    assert_eq!(result.values["power_role"], Value::Integer(1));
    assert_eq!(result.values["data_role"], Value::Integer(1));
}
