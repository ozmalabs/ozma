//! Bounded reference adapter from canonical Device IR programs to Device HAL ABI v1.
//!
//! This adapter is the portable IR path for the reference Core. It currently
//! supports init/sample programs and the operation subset representable by
//! `DeviceHalOperationV1`; unsupported operations and control programs fail
//! while loading, before a HAL can be called.

use crate::{
    DeviceHalOperationV1, DeviceHalRequestV1, DeviceHalResultV1, FeatureModule, FeatureValue,
    FirmwareHal, MAX_HAL_TIMEOUT_MS,
};
use ozma_device_ir::{
    Bus, BusAction, BusBinding, DeviceInstance, DeviceIo, DeviceSpec, Step, TypecField, Value,
    DEVICE_RUNTIME_ABI,
};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_DEVICE_IR_SPEC_BYTES: usize = 1024 * 1024;
const DEVICE_HAL_ABI_VERSION: u32 = 1;
const DELAY_BINDING_ID: &str = "runtime.delay";

#[derive(Debug, thiserror::Error)]
pub enum OzmaIrModuleError {
    #[error("Device IR spec exceeds the input limit")]
    TooLarge,
    #[error("Device IR JSON is malformed")]
    InvalidJson(#[from] serde_json::Error),
    #[error("Device IR spec is invalid: {0}")]
    InvalidSpec(String),
    #[error("Device IR ABI {found} is unsupported; expected {expected}")]
    AbiMismatch { expected: u32, found: u32 },
    #[error("Device IR operation is not supported by Device HAL ABI v1: {0}")]
    UnsupportedOperation(&'static str),
    #[error("Device IR operation refers to an incompatible bus binding: {0}")]
    BusMismatch(String),
    #[error("declared module capabilities do not exactly match Device IR operations")]
    CapabilitySetMismatch,
}

/// Executable Device IR module for the reference firmware Core.
///
/// `from_json` accepts the canonical `DeviceSpec` document, not a host-signed
/// artifact envelope. Manifest signature/target policy remains the loader's
/// responsibility. Module capabilities are derived from the init/sample
/// program and must match the manifest declaration exactly.
pub struct OzmaIrFeatureModule {
    spec: DeviceSpec,
    instance: DeviceInstance,
    required_capabilities: Vec<String>,
    values: BTreeMap<String, Value>,
}

impl OzmaIrFeatureModule {
    pub fn from_json(
        json: &[u8],
        device_ir_abi: u32,
        declared_capabilities: &[String],
    ) -> Result<Self, OzmaIrModuleError> {
        if json.len() > MAX_DEVICE_IR_SPEC_BYTES {
            return Err(OzmaIrModuleError::TooLarge);
        }
        if device_ir_abi != DEVICE_RUNTIME_ABI {
            return Err(OzmaIrModuleError::AbiMismatch {
                expected: DEVICE_RUNTIME_ABI,
                found: device_ir_abi,
            });
        }
        let spec: DeviceSpec = serde_json::from_slice(json)?;
        let instance = DeviceInstance::new(&spec)
            .map_err(|error| OzmaIrModuleError::InvalidSpec(error.to_string()))?;
        let mut capabilities = BTreeSet::new();
        let bindings: BTreeMap<_, _> = spec.buses.iter().map(|b| (b.id.as_str(), b)).collect();
        for step in spec.program.init.iter().chain(&spec.program.sample) {
            collect_capabilities(step, &bindings, &mut capabilities)?;
        }
        for control in spec.program.controls.values() {
            for step in control.steps() {
                collect_capabilities(step, &bindings, &mut capabilities)?;
            }
        }
        let declared: BTreeSet<_> = declared_capabilities.iter().cloned().collect();
        if declared.len() != declared_capabilities.len() || declared != capabilities {
            return Err(OzmaIrModuleError::CapabilitySetMismatch);
        }
        Ok(Self {
            spec,
            instance,
            required_capabilities: capabilities.into_iter().collect(),
            values: BTreeMap::new(),
        })
    }

    pub fn values(&self) -> &BTreeMap<String, Value> {
        &self.values
    }

    fn run_init(&mut self, hal: &mut dyn FirmwareHal) -> Result<(), String> {
        let mut io = HalDeviceIo {
            hal,
            allowed: self.required_capabilities.iter().cloned().collect(),
        };
        let result = self
            .instance
            .initialize(&mut io)
            .map_err(|error| error.to_string())?;
        self.values = result.values;
        Ok(())
    }

    fn run_sample(&mut self, hal: &mut dyn FirmwareHal) -> Result<(), String> {
        let mut io = HalDeviceIo {
            hal,
            allowed: self.required_capabilities.iter().cloned().collect(),
        };
        let result = self
            .instance
            .sample(&mut io)
            .map_err(|error| error.to_string())?;
        self.values = result.values;
        Ok(())
    }

    fn run_control(
        &mut self,
        name: &str,
        params: &BTreeMap<String, FeatureValue>,
        hal: &mut dyn FirmwareHal,
    ) -> Result<BTreeMap<String, FeatureValue>, String> {
        let device_params = params
            .iter()
            .map(|(key, value)| {
                let value = match value {
                    FeatureValue::Integer(value) => Value::Integer(*value),
                    FeatureValue::Boolean(value) => Value::Boolean(*value),
                    FeatureValue::Bytes(value) => Value::Bytes(value.clone()),
                };
                (key.clone(), value)
            })
            .collect();
        let mut io = HalDeviceIo {
            hal,
            allowed: self.required_capabilities.iter().cloned().collect(),
        };
        let result = self
            .instance
            .control_with_params(name, &device_params, &mut io)
            .map_err(|error| error.to_string())?;
        self.values = result.values.clone();
        Ok(result
            .values
            .into_iter()
            .map(|(key, value)| {
                let value = match value {
                    Value::Integer(value) => FeatureValue::Integer(value),
                    Value::Boolean(value) => FeatureValue::Boolean(value),
                    Value::Bytes(value) => FeatureValue::Bytes(value),
                };
                (key, value)
            })
            .collect())
    }
}

impl FeatureModule for OzmaIrFeatureModule {
    fn id(&self) -> &str {
        &self.spec.id
    }

    fn runtime_abi(&self) -> u32 {
        DEVICE_RUNTIME_ABI
    }

    fn required_capabilities(&self) -> &[String] {
        &self.required_capabilities
    }

    fn initialize(&mut self, hal: &mut dyn FirmwareHal) -> Result<(), String> {
        self.run_init(hal)
    }

    fn step(&mut self, hal: &mut dyn FirmwareHal) -> Result<(), String> {
        self.run_sample(hal)
    }

    fn control(
        &mut self,
        name: &str,
        params: &BTreeMap<String, FeatureValue>,
        hal: &mut dyn FirmwareHal,
    ) -> Result<BTreeMap<String, FeatureValue>, String> {
        self.run_control(name, params, hal)
    }
}

struct HalDeviceIo<'a> {
    hal: &'a mut dyn FirmwareHal,
    allowed: BTreeSet<String>,
}

impl HalDeviceIo<'_> {
    fn invoke(
        &mut self,
        binding_id: &str,
        deadline_ms: u32,
        operation: DeviceHalOperationV1,
    ) -> Result<Option<Value>, String> {
        let capability = operation.required_capability().to_owned();
        if !self.allowed.contains(&capability) {
            return Err(format!(
                "Device IR requested undeclared capability `{capability}`"
            ));
        }
        let request = DeviceHalRequestV1 {
            abi_version: DEVICE_HAL_ABI_VERSION,
            binding_id: binding_id.to_owned(),
            capability,
            deadline_ms,
            operation,
        };
        let result = self.hal.invoke(&request).map_err(|error| error.0)?;
        match result {
            DeviceHalResultV1::Unit => Ok(None),
            DeviceHalResultV1::Boolean(value) => Ok(Some(Value::Boolean(value))),
            DeviceHalResultV1::Integer(value) => Ok(Some(Value::Integer(value))),
            DeviceHalResultV1::Bytes(value) => Ok(Some(Value::Bytes(value))),
        }
    }
}

impl DeviceIo for HalDeviceIo<'_> {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        let (operation, deadline_ms) = match (&binding.bus, action) {
            (Bus::I2c { address, .. }, BusAction::Write(data)) => (
                DeviceHalOperationV1::I2cWrite {
                    address: *address,
                    data,
                },
                MAX_HAL_TIMEOUT_MS,
            ),
            (Bus::I2c { address, .. }, BusAction::Read { length }) => (
                DeviceHalOperationV1::I2cRead {
                    address: *address,
                    length,
                },
                MAX_HAL_TIMEOUT_MS,
            ),
            (Bus::I2c { address, .. }, BusAction::WriteRead { write, read_length }) => (
                DeviceHalOperationV1::I2cWriteRead {
                    address: *address,
                    write,
                    read_length,
                },
                MAX_HAL_TIMEOUT_MS,
            ),
            (Bus::Spi { mode, max_hz, .. }, BusAction::SpiTransfer { tx, rx_length }) => (
                DeviceHalOperationV1::SpiTransfer {
                    write: tx,
                    read_length: rx_length,
                    mode: *mode,
                    speed_hz: *max_hz,
                },
                MAX_HAL_TIMEOUT_MS,
            ),
            (Bus::Uart { .. }, BusAction::UartWrite(data)) => {
                (DeviceHalOperationV1::UartWrite { data }, MAX_HAL_TIMEOUT_MS)
            }
            (Bus::Uart { .. }, BusAction::UartRead { length, timeout_ms }) => {
                (DeviceHalOperationV1::UartRead { length }, timeout_ms)
            }
            (Bus::Gpio { .. }, BusAction::GpioSet(value)) => (
                DeviceHalOperationV1::GpioWrite { value },
                MAX_HAL_TIMEOUT_MS,
            ),
            (Bus::Gpio { .. }, BusAction::GpioRead) => {
                (DeviceHalOperationV1::GpioRead, MAX_HAL_TIMEOUT_MS)
            }
            (Bus::Adc { .. }, BusAction::AdcRead { samples }) => (
                DeviceHalOperationV1::AdcRead { samples },
                MAX_HAL_TIMEOUT_MS,
            ),
            (
                Bus::Pwm { .. },
                BusAction::PwmSet {
                    frequency_hz,
                    duty_permille,
                },
            ) => (
                DeviceHalOperationV1::PwmWrite {
                    frequency_hz,
                    duty_permille,
                },
                MAX_HAL_TIMEOUT_MS,
            ),
            (
                Bus::Can {
                    extended,
                    data_bitrate,
                    ..
                },
                BusAction::CanSend { id, data, fd, brs },
            ) if !fd || data_bitrate.is_some() => (
                DeviceHalOperationV1::CanSend {
                    identifier: id,
                    extended: Some(*extended),
                    data,
                    fd,
                    brs,
                },
                MAX_HAL_TIMEOUT_MS,
            ),
            (
                Bus::Can { data_bitrate, .. },
                BusAction::CanReceive {
                    filter,
                    length,
                    timeout_ms,
                    fd,
                },
            ) if !fd || data_bitrate.is_some() => (
                DeviceHalOperationV1::CanReceive {
                    id: filter.id,
                    mask: filter.mask,
                    extended: filter.extended,
                    length,
                    fd,
                },
                timeout_ms,
            ),
            (
                Bus::Uart { .. },
                BusAction::UartReadFrame {
                    sync_prefix,
                    frame_length,
                    max_scan_bytes,
                    timeout_ms,
                },
            ) => (
                DeviceHalOperationV1::UartReadFrame {
                    sync_prefix,
                    frame_length,
                    max_scan_bytes,
                },
                timeout_ms,
            ),
            (Bus::Gpio { .. }, BusAction::GpioPulse { value, duration_ms }) => (
                DeviceHalOperationV1::GpioPulse { value, duration_ms },
                duration_ms,
            ),
            (Bus::OneWire { .. }, BusAction::OneWireReadTemperature { rom_id }) => (
                DeviceHalOperationV1::OneWireReadTemperature { rom_id },
                MAX_HAL_TIMEOUT_MS,
            ),
            (Bus::Typec {}, BusAction::TypecRead { field }) => (
                DeviceHalOperationV1::TypecRead {
                    field: typec_field_name(field).to_owned(),
                },
                MAX_HAL_TIMEOUT_MS,
            ),
            _ => return Err("Device IR bus action is unsupported by HAL ABI v1".into()),
        };
        self.invoke(&binding.id, deadline_ms, operation)
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        self.invoke(
            DELAY_BINDING_ID,
            milliseconds,
            DeviceHalOperationV1::Delay {
                duration_ms: milliseconds,
            },
        )
        .map(|_| ())
    }
}

fn typec_field_name(field: TypecField) -> &'static str {
    match field {
        TypecField::Connected => "connected",
        TypecField::PowerRole => "power_role",
        TypecField::DataRole => "data_role",
    }
}

fn collect_capabilities(
    step: &Step,
    bindings: &BTreeMap<&str, &BusBinding>,
    capabilities: &mut BTreeSet<String>,
) -> Result<(), OzmaIrModuleError> {
    let mut add = |bus_id: &str, expected: &[(&str, &str)]| {
        let binding = bindings
            .get(bus_id)
            .ok_or_else(|| OzmaIrModuleError::BusMismatch(format!("unknown bus `{bus_id}`")))?;
        let bus_kind = match binding.bus {
            Bus::I2c { .. } => "i2c",
            Bus::Spi { .. } => "spi",
            Bus::Can { .. } => "can",
            Bus::Uart { .. } => "uart",
            Bus::Gpio { .. } => "gpio",
            Bus::Adc { .. } => "adc",
            Bus::Pwm { .. } => "pwm",
            Bus::OneWire { .. } => "onewire",
            Bus::Typec {} => "typec",
        };
        let Some((_, capability)) = expected.iter().find(|(kind, _)| *kind == bus_kind) else {
            return Err(OzmaIrModuleError::BusMismatch(format!(
                "operation requires a different bus than `{bus_id}`"
            )));
        };
        capabilities.insert((*capability).to_owned());
        Ok::<_, OzmaIrModuleError>(())
    };
    match step {
        Step::Write { bus, .. } => add(bus, &[("i2c", "i2c.write")])?,
        Step::WriteExpr { bus, .. } => add(bus, &[("i2c", "i2c.write"), ("spi", "spi.transfer")])?,
        Step::Read { bus, .. } => add(bus, &[("i2c", "i2c.read")])?,
        Step::WriteRead { bus, .. } => add(bus, &[("i2c", "i2c.transfer")])?,
        Step::SpiTransfer { bus, .. } | Step::SpiWriteExpr { bus, .. } => {
            add(bus, &[("spi", "spi.transfer")])?
        }
        Step::CanSend { bus, .. } => add(bus, &[("can", "can.send")])?,
        Step::CanReceive { bus, .. } => add(bus, &[("can", "can.receive")])?,
        Step::UartWrite { bus, .. } => add(bus, &[("uart", "uart.write")])?,
        Step::UartRead { bus, .. } => add(bus, &[("uart", "uart.read")])?,
        Step::GpioSet { bus, .. } => add(bus, &[("gpio", "gpio.write")])?,
        Step::GpioRead { bus, .. } => add(bus, &[("gpio", "gpio.read")])?,
        Step::AdcRead { bus, .. } => add(bus, &[("adc", "adc.read")])?,
        Step::PwmSet { bus, .. } => add(bus, &[("pwm", "pwm.write")])?,
        Step::OneWireReadTemperature { bus, .. } => {
            add(bus, &[("onewire", "onewire.temperature.read")])?
        }
        Step::TypecRead { bus, .. } => add(bus, &[("typec", "typec.read")])?,
        Step::Delay { .. } => {
            capabilities.insert("time.delay".into());
        }
        Step::Repeat { steps, .. } => {
            for nested in steps {
                collect_capabilities(nested, bindings, capabilities)?;
            }
        }
        Step::UartReadFrame { bus, .. } => add(bus, &[("uart", "uart.read")])?,
        Step::GpioPulse { bus, .. } => add(bus, &[("gpio", "gpio.pulse")])?,
        Step::Let { .. } | Step::Assert { .. } | Step::Emit { .. } => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CompositionPolicy, CoreError, CoreManifestEntry, DeviceHalOperationV1 as Op,
        DeviceHalRequestV1 as Request, DeviceHalResultV1 as ResultValue, FirmwareCore,
        FirmwareManifestV1, FirmwarePayloads, HalError, HalManifestEntry, ModuleManifestEntry,
        ModulePayload, Target,
    };
    use ozma_device_ir::{CanFilter, Value};
    use std::{cell::RefCell, collections::VecDeque, rc::Rc};

    fn bme_spec_json() -> &'static [u8] {
        include_bytes!("../../examples/device/bme280.device.json")
    }

    fn le16(value: i64) -> [u8; 2] {
        (value as i16).to_le_bytes()
    }

    fn calibration() -> (Vec<u8>, Vec<u8>) {
        let t = [27504, 26435, -1000];
        let p = [36477, -10685, 3024, 2855, 140, -7, 15500, -14600, 6000];
        let mut low = Vec::new();
        low.extend_from_slice(&le16(t[0]));
        for value in &t[1..] {
            low.extend_from_slice(&le16(*value));
        }
        for value in p {
            low.extend_from_slice(&le16(value));
        }
        low.push(0);
        low.push(75);
        let h = [362, 0, 325, 50, 30];
        let mut high = Vec::new();
        high.extend_from_slice(&le16(h[0]));
        high.push(h[1] as u8);
        high.push((h[2] >> 4) as u8);
        high.push(((h[2] & 0xf) | ((h[3] & 0xf) << 4)) as u8);
        high.push((h[3] >> 4) as u8);
        high.push(h[4] as u8);
        (low, high)
    }

    fn measurement() -> Vec<u8> {
        let adc_p = 415_148u32;
        let adc_t = 519_888u32;
        let adc_h = 32_257u16;
        vec![
            (adc_p >> 12) as u8,
            (adc_p >> 4) as u8,
            ((adc_p & 0xf) << 4) as u8,
            (adc_t >> 12) as u8,
            (adc_t >> 4) as u8,
            ((adc_t & 0xf) << 4) as u8,
            (adc_h >> 8) as u8,
            adc_h as u8,
        ]
    }

    fn expected_bus_actions() -> VecDeque<(BusAction, Option<Value>)> {
        let (calib_lo, calib_hi) = calibration();
        VecDeque::from([
            (
                BusAction::WriteRead {
                    write: vec![0xd0],
                    read_length: 1,
                },
                Some(Value::Bytes(vec![0x60])),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0x88],
                    read_length: 26,
                },
                Some(Value::Bytes(calib_lo)),
            ),
            (
                BusAction::WriteRead {
                    write: vec![0xe1],
                    read_length: 7,
                },
                Some(Value::Bytes(calib_hi)),
            ),
            (BusAction::Write(vec![0xf2, 1]), None),
            (BusAction::Write(vec![0xf4, 0x49]), None),
            (
                BusAction::WriteRead {
                    write: vec![0xf7],
                    read_length: 8,
                },
                Some(Value::Bytes(measurement())),
            ),
        ])
    }

    struct DirectTranscript {
        expected: VecDeque<(BusAction, Option<Value>)>,
        actions: Vec<BusAction>,
    }

    impl DeviceIo for DirectTranscript {
        fn perform(
            &mut self,
            binding: &BusBinding,
            action: BusAction,
        ) -> Result<Option<Value>, String> {
            assert_eq!(binding.id, "i2c");
            assert_eq!(
                binding.bus,
                Bus::I2c {
                    address: 0x76,
                    ten_bit: false
                }
            );
            let (expected, result) = self.expected.pop_front().ok_or("unexpected I2C action")?;
            assert_eq!(action, expected);
            self.actions.push(action);
            Ok(result)
        }

        fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
            assert_eq!(milliseconds, 10);
            Ok(())
        }
    }

    struct HalTranscript {
        target: Target,
        capabilities: BTreeSet<String>,
        responses: VecDeque<ResultValue>,
        calls: Vec<Request>,
    }

    impl FirmwareHal for HalTranscript {
        fn target(&self) -> &Target {
            &self.target
        }
        fn abi(&self) -> u32 {
            1
        }
        fn capabilities(&self) -> &BTreeSet<String> {
            &self.capabilities
        }
        fn invoke(&mut self, request: &Request) -> Result<ResultValue, HalError> {
            if !self.capabilities.contains(&request.capability) {
                return Err(HalError("test HAL capability denied".into()));
            }
            self.calls.push(request.clone());
            self.responses
                .pop_front()
                .ok_or_else(|| HalError("unexpected HAL request".into()))
        }
    }

    fn hal_request(binding_id: &str, deadline_ms: u32, operation: Op) -> Request {
        Request {
            abi_version: 1,
            binding_id: binding_id.into(),
            capability: operation.required_capability().into(),
            deadline_ms,
            operation,
        }
    }

    fn bme_hal_trace() -> Vec<Request> {
        vec![
            hal_request(
                "i2c",
                MAX_HAL_TIMEOUT_MS,
                Op::I2cWriteRead {
                    address: 0x76,
                    write: vec![0xd0],
                    read_length: 1,
                },
            ),
            hal_request(
                "i2c",
                MAX_HAL_TIMEOUT_MS,
                Op::I2cWriteRead {
                    address: 0x76,
                    write: vec![0x88],
                    read_length: 26,
                },
            ),
            hal_request(
                "i2c",
                MAX_HAL_TIMEOUT_MS,
                Op::I2cWriteRead {
                    address: 0x76,
                    write: vec![0xe1],
                    read_length: 7,
                },
            ),
            hal_request(
                "i2c",
                MAX_HAL_TIMEOUT_MS,
                Op::I2cWrite {
                    address: 0x76,
                    data: vec![0xf2, 1],
                },
            ),
            hal_request(
                "i2c",
                MAX_HAL_TIMEOUT_MS,
                Op::I2cWrite {
                    address: 0x76,
                    data: vec![0xf4, 0x49],
                },
            ),
            hal_request("runtime.delay", 10, Op::Delay { duration_ms: 10 }),
            hal_request(
                "i2c",
                MAX_HAL_TIMEOUT_MS,
                Op::I2cWriteRead {
                    address: 0x76,
                    write: vec![0xf7],
                    read_length: 8,
                },
            ),
        ]
    }

    fn bme_responses() -> VecDeque<ResultValue> {
        let (low, high) = calibration();
        VecDeque::from([
            ResultValue::Bytes(vec![0x60]),
            ResultValue::Bytes(low),
            ResultValue::Bytes(high),
            ResultValue::Unit,
            ResultValue::Unit,
            ResultValue::Unit,
            ResultValue::Bytes(measurement()),
        ])
    }

    fn bme_module() -> OzmaIrFeatureModule {
        let caps = ["i2c.transfer", "i2c.write", "time.delay"].map(str::to_owned);
        OzmaIrFeatureModule::from_json(bme_spec_json(), DEVICE_RUNTIME_ABI, &caps).unwrap()
    }

    fn gpio_control_spec_json() -> Vec<u8> {
        let mut spec: serde_json::Value = serde_json::from_slice(bme_spec_json()).unwrap();
        spec["id"] = serde_json::json!("gpio-control-fixture");
        spec["buses"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": "relay",
                "kind": "gpio",
                "chip": "logical",
                "line": 7
            }));
        spec["program"]["init"] = serde_json::json!([]);
        spec["program"]["sample"] = serde_json::json!([]);
        spec["program"]["controls"] = serde_json::json!({
            "set_level": {
                "parameters": {
                    "level": {"type": "integer", "required": true, "min": 0, "max": 1000}
                },
                "steps": [
                    {"op": "gpio_set", "bus": "relay", "value": true},
                    {"op": "gpio_set", "bus": "relay", "value": false},
                    {"op": "emit", "output": "level", "value": {"fn": "var", "name": "level"}}
                ]
            }
        });
        let output = spec["outputs"][0].clone();
        let mut output = output;
        output["id"] = serde_json::json!("level");
        output["kind"] = serde_json::json!("sensor");
        output["unit"] = serde_json::json!("raw");
        output["decimal_places"] = serde_json::json!(0);
        output["range"] = serde_json::Value::Null;
        spec["outputs"] = serde_json::json!([output]);
        serde_json::to_vec(&spec).unwrap()
    }

    fn control_policy(target: Target, granted_capabilities: BTreeSet<String>) -> CompositionPolicy {
        CompositionPolicy {
            target,
            core_abi: 1,
            supported_core_abis: BTreeSet::from([1]),
            supported_hal_abis: BTreeSet::from([1]),
            supported_module_abis: BTreeSet::from([DEVICE_RUNTIME_ABI]),
            supported_device_ir_abis: BTreeSet::from([DEVICE_RUNTIME_ABI]),
            granted_capabilities,
        }
    }

    struct DirectGpioTrace {
        actions: Vec<bool>,
    }

    impl DeviceIo for DirectGpioTrace {
        fn perform(
            &mut self,
            binding: &BusBinding,
            action: BusAction,
        ) -> Result<Option<Value>, String> {
            assert_eq!(binding.id, "relay");
            match action {
                BusAction::GpioSet(value) => self.actions.push(value),
                _ => return Err("unexpected direct GPIO action".into()),
            }
            Ok(None)
        }

        fn delay_ms(&mut self, _: u32) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn firmware_core_executes_typed_device_ir_controls_through_filtered_hal() {
        let json = gpio_control_spec_json();
        let spec: DeviceSpec = serde_json::from_slice(&json).unwrap();
        let mut direct = DeviceInstance::new(&spec).unwrap();
        let mut direct_io = DirectGpioTrace {
            actions: Vec::new(),
        };
        direct.initialize(&mut direct_io).unwrap();
        let expected = direct
            .control_with_params(
                "set_level",
                &BTreeMap::from([("level".into(), Value::Integer(250))]),
                &mut direct_io,
            )
            .unwrap();
        assert_eq!(direct_io.actions, [true, false]);

        let target = Target {
            family: "simulator".into(),
            model: "gpio-control-fixture".into(),
        };
        let mut hal = HalTranscript {
            target: target.clone(),
            capabilities: BTreeSet::from(["gpio.write".into()]),
            responses: VecDeque::from([ResultValue::Unit, ResultValue::Unit]),
            calls: Vec::new(),
        };
        let module =
            OzmaIrFeatureModule::from_json(&json, DEVICE_RUNTIME_ABI, &["gpio.write".into()])
                .unwrap();
        let mut core = FirmwareCore::new(
            control_policy(target, BTreeSet::from(["gpio.write".into()])),
            &mut hal,
            vec![Box::new(module)],
        )
        .unwrap();
        core.start().unwrap();
        let outputs = core
            .control(
                "gpio-control-fixture",
                "set_level",
                &BTreeMap::from([("level".into(), FeatureValue::Integer(250))]),
            )
            .unwrap();

        assert_eq!(
            outputs,
            BTreeMap::from([("level".into(), FeatureValue::Integer(250))])
        );
        assert_eq!(
            outputs["level"],
            match expected.values["level"] {
                Value::Integer(value) => FeatureValue::Integer(value),
                _ => panic!("expected Boolean output"),
            }
        );
        assert_eq!(
            hal.calls,
            [true, false]
                .into_iter()
                .map(|value| { hal_request("relay", MAX_HAL_TIMEOUT_MS, Op::GpioWrite { value },) })
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn controls_reject_bad_parameters_and_unknown_targets_without_hal_calls() {
        let json = gpio_control_spec_json();
        let module =
            OzmaIrFeatureModule::from_json(&json, DEVICE_RUNTIME_ABI, &["gpio.write".into()])
                .unwrap();
        let target = Target {
            family: "simulator".into(),
            model: "gpio-control-fixture".into(),
        };
        let mut hal = HalTranscript {
            target: target.clone(),
            capabilities: BTreeSet::from(["gpio.write".into()]),
            responses: VecDeque::new(),
            calls: Vec::new(),
        };
        let mut core = FirmwareCore::new(
            control_policy(target, BTreeSet::from(["gpio.write".into()])),
            &mut hal,
            vec![Box::new(module)],
        )
        .unwrap();
        core.start().unwrap();
        let error = core
            .control("missing-module", "set_level", &BTreeMap::new())
            .unwrap_err();
        assert_eq!(error, CoreError::ModuleNotFound("missing-module".into()));
        let error = core
            .control(
                "gpio-control-fixture",
                "set_level",
                &BTreeMap::from([("level".into(), FeatureValue::Integer(1001))]),
            )
            .unwrap_err();
        assert!(matches!(
            error,
            CoreError::ModuleFailure {
                stage: crate::ModuleStage::Control,
                ..
            }
        ));
        assert!(hal.calls.is_empty());
    }

    #[test]
    fn unknown_control_fails_module_lifecycle_without_hal_calls() {
        let target = Target {
            family: "simulator".into(),
            model: "gpio-control-fixture".into(),
        };
        let module = OzmaIrFeatureModule::from_json(
            &gpio_control_spec_json(),
            DEVICE_RUNTIME_ABI,
            &["gpio.write".into()],
        )
        .unwrap();
        let mut hal = HalTranscript {
            target: target.clone(),
            capabilities: BTreeSet::from(["gpio.write".into()]),
            responses: VecDeque::new(),
            calls: Vec::new(),
        };
        let mut core = FirmwareCore::new(
            control_policy(target, BTreeSet::from(["gpio.write".into()])),
            &mut hal,
            vec![Box::new(module)],
        )
        .unwrap();
        core.start().unwrap();
        let error = core
            .control("gpio-control-fixture", "missing-control", &BTreeMap::new())
            .unwrap_err();
        assert!(matches!(
            error,
            CoreError::ModuleFailure {
                stage: crate::ModuleStage::Control,
                ..
            }
        ));
        assert!(hal.calls.is_empty());
    }

    #[test]
    fn control_capability_must_be_granted_at_composition() {
        let target = Target {
            family: "simulator".into(),
            model: "gpio-control-fixture".into(),
        };
        let module = OzmaIrFeatureModule::from_json(
            &gpio_control_spec_json(),
            DEVICE_RUNTIME_ABI,
            &["gpio.write".into()],
        )
        .unwrap();
        let calls = Rc::new(RefCell::new(0));
        struct NoopHal {
            target: Target,
            calls: Rc<RefCell<usize>>,
        }
        impl FirmwareHal for NoopHal {
            fn target(&self) -> &Target {
                &self.target
            }
            fn abi(&self) -> u32 {
                1
            }
            fn capabilities(&self) -> &BTreeSet<String> {
                static CAPS: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
                CAPS.get_or_init(|| BTreeSet::from(["gpio.write".into()]))
            }
            fn invoke(&mut self, _: &Request) -> Result<ResultValue, HalError> {
                *self.calls.borrow_mut() += 1;
                Ok(ResultValue::Unit)
            }
        }
        let mut hal = NoopHal {
            target: target.clone(),
            calls: calls.clone(),
        };
        let error = FirmwareCore::new(
            control_policy(target, BTreeSet::new()),
            &mut hal,
            vec![Box::new(module)],
        )
        .err()
        .unwrap();
        assert!(matches!(error, CoreError::MissingGrantedCapability { .. }));
        assert_eq!(*calls.borrow(), 0);
    }

    #[test]
    fn bme280_ir_executes_through_typed_hal_with_matching_outputs_and_trace() {
        let json = bme_spec_json();
        let spec: DeviceSpec = serde_json::from_slice(json).unwrap();
        let mut direct = DeviceInstance::new(&spec).unwrap();
        let mut direct_io = DirectTranscript {
            expected: expected_bus_actions(),
            actions: Vec::new(),
        };
        direct.initialize(&mut direct_io).unwrap();
        let expected = direct.sample(&mut direct_io).unwrap();
        assert!(direct_io.expected.is_empty());

        let mut module = bme_module();
        let expected_trace = bme_hal_trace();
        let mut hal = HalTranscript {
            target: Target {
                family: "simulator".into(),
                model: "bme280-fixture".into(),
            },
            capabilities: module.required_capabilities().iter().cloned().collect(),
            responses: bme_responses(),
            calls: Vec::new(),
        };
        module.initialize(&mut hal).unwrap();
        module.step(&mut hal).unwrap();

        assert_eq!(module.values(), &expected.values);
        assert_eq!(hal.calls, expected_trace);
        assert_eq!(
            module.values(),
            &BTreeMap::from([
                ("temperature".into(), Value::Integer(2508)),
                ("pressure".into(), Value::Integer(10_065_325)),
                ("relative_humidity".into(), Value::Integer(6327)),
            ])
        );

        // Exercise the same feature through the manifest loader and Core
        // lifecycle, not only through the adapter callback directly.
        let target = Target {
            family: "simulator".into(),
            model: "bme280-fixture".into(),
        };
        let core_payload = b"reference-core".to_vec();
        let hal_payload = b"simulated-bme280-hal".to_vec();
        let module_payload = json.to_vec();
        let caps = ["i2c.transfer", "i2c.write", "time.delay"].map(str::to_owned);
        let manifest = FirmwareManifestV1 {
            format_version: 1,
            target: target.clone(),
            core: CoreManifestEntry {
                id: "ozma.core.reference".into(),
                version: "0.1.0".into(),
                core_abi: 1,
                artifact_sha256: super::super::sha256_hex(&core_payload),
            },
            hal: HalManifestEntry {
                id: "ozma.hal.simulator".into(),
                version: "0.1.0".into(),
                hal_abi: 1,
                target: target.clone(),
                capabilities: caps.to_vec(),
                artifact_sha256: super::super::sha256_hex(&hal_payload),
            },
            modules: vec![ModuleManifestEntry::OzmaIr {
                id: "bme280".into(),
                version: "1.0.0".into(),
                required_capabilities: caps.to_vec(),
                artifact_sha256: super::super::sha256_hex(&module_payload),
                device_ir_abi: DEVICE_RUNTIME_ABI,
            }],
        };
        let manifest_json = serde_json::to_vec(&manifest).unwrap();
        let payloads = FirmwarePayloads {
            core: core_payload,
            hal: hal_payload,
            modules: BTreeMap::from([(
                "bme280".into(),
                ModulePayload {
                    artifact: module_payload,
                    source_ir: None,
                },
            )]),
        };
        let granted_capabilities = caps.iter().cloned().collect();
        let policy = CompositionPolicy {
            target: target.clone(),
            core_abi: 1,
            supported_core_abis: BTreeSet::from([1]),
            supported_hal_abis: BTreeSet::from([1]),
            supported_module_abis: BTreeSet::from([DEVICE_RUNTIME_ABI]),
            supported_device_ir_abis: BTreeSet::from([DEVICE_RUNTIME_ABI]),
            granted_capabilities,
        };
        let mut core_hal = HalTranscript {
            target,
            capabilities: caps.iter().cloned().collect(),
            responses: bme_responses(),
            calls: Vec::new(),
        };
        {
            let module = OzmaIrFeatureModule::from_json(json, DEVICE_RUNTIME_ABI, &caps).unwrap();
            let mut core = match FirmwareCore::from_manifest_json(
                policy,
                &mut core_hal,
                &manifest_json,
                &payloads,
                vec![Box::new(module)],
            ) {
                Ok(core) => core,
                Err(error) => panic!("manifest composition failed: {error}"),
            };
            core.start().unwrap();
            core.step().unwrap();
        }
        assert_eq!(core_hal.calls, expected_trace);
    }

    #[test]
    fn maps_uart_frame_gpio_pulse_and_fd_can_actions_to_typed_hal() {
        let target = Target {
            family: "simulator".into(),
            model: "typed-hal-actions".into(),
        };
        let capabilities = BTreeSet::from([
            "uart.read".into(),
            "gpio.pulse".into(),
            "can.send".into(),
            "can.receive".into(),
        ]);
        let mut hal = HalTranscript {
            target,
            capabilities: capabilities.clone(),
            responses: VecDeque::from([
                ResultValue::Bytes(vec![0x42, 0x4d, 1, 2]),
                ResultValue::Unit,
                ResultValue::Unit,
                ResultValue::Bytes(vec![0xaa; 12]),
            ]),
            calls: Vec::new(),
        };
        let mut io = HalDeviceIo {
            hal: &mut hal,
            allowed: capabilities,
        };
        let uart = BusBinding {
            id: "uart.sensor".into(),
            bus: Bus::Uart {
                interface: "uart0".into(),
                baud: 115_200,
                data_bits: 8,
                parity: ozma_device_ir::Parity::None,
                stop_bits: 1,
            },
        };
        assert_eq!(
            io.perform(
                &uart,
                BusAction::UartReadFrame {
                    sync_prefix: vec![0x42, 0x4d],
                    frame_length: 4,
                    max_scan_bytes: 16,
                    timeout_ms: 250,
                }
            )
            .unwrap(),
            Some(Value::Bytes(vec![0x42, 0x4d, 1, 2]))
        );
        let gpio = BusBinding {
            id: "gpio.relay".into(),
            bus: Bus::Gpio {
                chip: "logical-chip".into(),
                line: 7,
            },
        };
        assert_eq!(
            io.perform(
                &gpio,
                BusAction::GpioPulse {
                    value: true,
                    duration_ms: 25,
                }
            )
            .unwrap(),
            None
        );
        let can = BusBinding {
            id: "can0".into(),
            bus: Bus::Can {
                interface: "can0".into(),
                bitrate: 500_000,
                extended: true,
                data_bitrate: Some(2_000_000),
            },
        };
        assert_eq!(
            io.perform(
                &can,
                BusAction::CanSend {
                    id: 0x123,
                    data: vec![1; 12],
                    fd: true,
                    brs: true,
                }
            )
            .unwrap(),
            None
        );
        assert_eq!(
            io.perform(
                &can,
                BusAction::CanReceive {
                    filter: CanFilter {
                        id: 0x120,
                        mask: 0x7f0,
                        extended: false,
                    },
                    length: 12,
                    timeout_ms: 250,
                    fd: true,
                }
            )
            .unwrap(),
            Some(Value::Bytes(vec![0xaa; 12]))
        );
        drop(io);
        assert_eq!(
            hal.calls
                .iter()
                .map(|call| call.operation.clone())
                .collect::<Vec<_>>(),
            vec![
                Op::UartReadFrame {
                    sync_prefix: vec![0x42, 0x4d],
                    frame_length: 4,
                    max_scan_bytes: 16,
                },
                Op::GpioPulse {
                    value: true,
                    duration_ms: 25,
                },
                Op::CanSend {
                    identifier: 0x123,
                    extended: Some(true),
                    data: vec![1; 12],
                    fd: true,
                    brs: true,
                },
                Op::CanReceive {
                    id: 0x120,
                    mask: 0x7f0,
                    extended: false,
                    length: 12,
                    fd: true,
                },
            ]
        );
        assert_eq!(hal.calls[0].deadline_ms, 250);
        assert_eq!(hal.calls[1].deadline_ms, 25);
        assert_eq!(hal.calls[3].deadline_ms, 250);
    }

    #[test]
    fn missing_operation_capabilities_fail_before_hal_invocation() {
        let mut spec: serde_json::Value = serde_json::from_slice(bme_spec_json()).unwrap();
        spec["buses"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": "gpio",
                "kind": "gpio",
                "chip": "planning-only",
                "line": 1
            }));
        spec["program"]["sample"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "op": "gpio_pulse",
                "bus": "gpio",
                "value": true,
                "duration_ms": 5
            }));
        let error = OzmaIrFeatureModule::from_json(
            &serde_json::to_vec(&spec).unwrap(),
            DEVICE_RUNTIME_ABI,
            &[
                "i2c.transfer".into(),
                "i2c.write".into(),
                "time.delay".into(),
            ],
        )
        .err()
        .unwrap();
        assert!(matches!(error, OzmaIrModuleError::CapabilitySetMismatch));
    }

    #[test]
    fn core_rejects_missing_ir_capability_grant_before_any_hal_call() {
        let module = bme_module();
        let required = module.required_capabilities().to_vec();
        let granted: BTreeSet<_> = required
            .iter()
            .filter(|capability| capability.as_str() != "i2c.transfer")
            .cloned()
            .collect();
        let target = Target {
            family: "simulator".into(),
            model: "bme280-fixture".into(),
        };
        let calls = Rc::new(RefCell::new(0));
        struct NoopHal {
            target: Target,
            caps: BTreeSet<String>,
            calls: Rc<RefCell<usize>>,
        }
        impl FirmwareHal for NoopHal {
            fn target(&self) -> &Target {
                &self.target
            }
            fn abi(&self) -> u32 {
                1
            }
            fn capabilities(&self) -> &BTreeSet<String> {
                &self.caps
            }
            fn invoke(&mut self, _: &Request) -> Result<ResultValue, HalError> {
                *self.calls.borrow_mut() += 1;
                Ok(ResultValue::Unit)
            }
        }
        let mut hal = NoopHal {
            target: target.clone(),
            caps: required.iter().cloned().collect(),
            calls: calls.clone(),
        };
        let policy = CompositionPolicy {
            target,
            core_abi: 1,
            supported_core_abis: BTreeSet::from([1]),
            supported_hal_abis: BTreeSet::from([1]),
            supported_module_abis: BTreeSet::from([DEVICE_RUNTIME_ABI]),
            supported_device_ir_abis: BTreeSet::from([DEVICE_RUNTIME_ABI]),
            granted_capabilities: granted,
        };
        let error = FirmwareCore::new(policy, &mut hal, vec![Box::new(module)])
            .err()
            .unwrap();
        assert!(matches!(
            error,
            CoreError::MissingGrantedCapability { ref capability, .. } if capability == "i2c.transfer"
        ));
        assert_eq!(*calls.borrow(), 0);
    }
}
