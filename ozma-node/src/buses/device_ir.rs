// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Adapter from the shared device IR executor to Ozma's allowlisted bus
//! service. Physical bus selection is supplied by the operator/configuration;
//! the device definition names only a logical bus binding.

use super::i2c::{I2cRdwrMessageRequest, I2cRdwrRequest};
use super::spi::SpiTransferRequest;
use super::{BusState, encode_hex, parse_hex_bytes};
use ozma_device_ir::{
    Bus, BusAction, BusBinding, CompiledArtifact, DeviceInstance, DeviceIo, ExecutionError,
    ExecutionResult, Value,
};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Clone)]
pub struct BusStateIo {
    state: BusState,
    i2c_bus_numbers: BTreeMap<String, u16>,
    spi_device_paths: BTreeMap<String, String>,
}

impl BusStateIo {
    /// Bind a device IR's logical I²C bus IDs to explicitly configured node
    /// bus numbers (for example `"i2c" -> 1`). Address allowlisting remains
    /// enforced by `BusState` for every transaction.
    pub fn new(state: BusState, i2c_bus_numbers: BTreeMap<String, u16>) -> Self {
        Self {
            state,
            i2c_bus_numbers,
            spi_device_paths: BTreeMap::new(),
        }
    }

    /// Bind logical SPI IDs to operator-configured device nodes. The
    /// spec's chip-select label is descriptive; this explicit path mapping and
    /// the `BusState` SPI allowlist determine where transfers may go.
    pub fn with_spi_device_paths(mut self, paths: BTreeMap<String, String>) -> Self {
        self.spi_device_paths = paths;
        self
    }

    fn i2c_transaction(
        &self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        let (address, ten_bit) = match &binding.bus {
            Bus::I2c { address, ten_bit } => (*address, *ten_bit),
            _ => return Err("I²C adapter received a non-I²C binding".into()),
        };
        let bus_number = self.i2c_bus_numbers.get(&binding.id).ok_or_else(|| {
            format!(
                "logical I²C bus `{}` is not mapped to an allowed node bus",
                binding.id
            )
        })?;
        let (messages, result_index, result_len) = match action {
            BusAction::Write(data) => (vec![write_message(data, ten_bit)], None, 0),
            BusAction::Read { length } => (
                vec![read_message(length as usize, ten_bit)],
                Some(0),
                length as usize,
            ),
            BusAction::WriteRead { write, read_length } => (
                vec![
                    write_message(write, ten_bit),
                    read_message(read_length as usize, ten_bit),
                ],
                Some(1),
                read_length as usize,
            ),
            _ => return Err("I²C adapter does not support this operation kind".into()),
        };
        let response = self
            .state
            .i2c_rdwr(
                &bus_number.to_string(),
                &format!("0x{address:x}"),
                I2cRdwrRequest { messages },
            )
            .map_err(|error| error.to_string())?;
        let Some(index) = result_index else {
            return Ok(None);
        };
        let encoded = response
            .messages
            .get(index)
            .and_then(|message| message.data.as_deref())
            .ok_or_else(|| "I²C backend returned no data for a read message".to_owned())?;
        let bytes = parse_hex_bytes(encoded, result_len).map_err(|error| error.to_string())?;
        if bytes.len() != result_len {
            return Err(format!(
                "I²C read returned {} bytes; expected {result_len}",
                bytes.len()
            ));
        }
        Ok(Some(Value::Bytes(bytes)))
    }

    fn spi_transaction(
        &self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        let (chip_select, mode, max_hz) = match &binding.bus {
            Bus::Spi {
                chip_select,
                mode,
                max_hz,
            } => (chip_select, *mode, *max_hz),
            _ => return Err("SPI adapter received a non-SPI binding".into()),
        };
        let device = self.spi_device_paths.get(&binding.id).ok_or_else(|| {
            format!(
                "logical SPI bus `{}` (chip-select label `{chip_select}`) is not mapped to an allowed node device",
                binding.id,
            )
        })?;
        let BusAction::SpiTransfer { tx, rx_length } = action else {
            return Err("SPI adapter does not support this operation kind".into());
        };
        let rx_length = rx_length as usize;
        let transfer_len = tx.len().saturating_add(rx_length);
        if transfer_len == 0 {
            return Err("SPI transfer must clock at least one byte".into());
        }
        // SPI is full duplex. Clock out response bytes with zeroes after the
        // command and return only those trailing response bytes.
        let mut transfer = tx;
        transfer.resize(transfer_len, 0);
        let response = self
            .state
            .spi_transfer(
                device,
                SpiTransferRequest {
                    tx: Some(encode_hex(&transfer)),
                    mode: Some(mode),
                    speed_hz: Some(max_hz),
                    bits: Some(8),
                    segments: None,
                },
            )
            .map_err(|error| error.to_string())?;
        let bytes =
            parse_hex_bytes(&response.rx, transfer_len).map_err(|error| error.to_string())?;
        if bytes.len() != transfer_len {
            return Err(format!(
                "SPI transfer returned {} bytes; expected {transfer_len}",
                bytes.len()
            ));
        }
        Ok(Some(Value::Bytes(
            bytes[transfer_len - rx_length..].to_vec(),
        )))
    }
}

/// A configured, persistent device-program instance backed by Ozma's bus
/// service. The lifetime ties the interpreter state to the catalog artifact
/// that owns its spec; callers should keep the decoded catalog alive for as
/// long as the device is active.
pub struct DeviceRunner<'a> {
    instance: DeviceInstance<'a>,
    io: BusStateIo,
}

impl<'a> DeviceRunner<'a> {
    /// Create a runner for one already-decoded artifact. Bus IDs in the spec
    /// must be mapped to node bus numbers explicitly; target addresses remain
    /// subject to the `BusState` allowlist on every operation.
    pub fn new(
        artifact: &'a CompiledArtifact,
        state: BusState,
        i2c_bus_numbers: BTreeMap<String, u16>,
    ) -> Result<Self, ExecutionError> {
        Ok(Self {
            instance: DeviceInstance::new(&artifact.spec)?,
            io: BusStateIo::new(state, i2c_bus_numbers),
        })
    }

    /// Bind logical SPI IDs to operator-configured device nodes. As with
    /// [`BusStateIo::with_spi_device_paths`], the IR chip-select label does
    /// not grant access; `BusState` checks its SPI allowlist on every transfer.
    pub fn with_spi_device_paths(mut self, paths: BTreeMap<String, String>) -> Self {
        self.io = self.io.with_spi_device_paths(paths);
        self
    }

    /// Run the initialization phase once. Calibration values and variables
    /// remain in the instance for later samples and controls.
    pub fn initialize(&mut self) -> Result<ExecutionResult, ExecutionError> {
        self.instance.initialize(&mut self.io)
    }

    /// Run one sample phase on the persistent instance.
    pub fn sample(&mut self) -> Result<ExecutionResult, ExecutionError> {
        self.instance.sample(&mut self.io)
    }

    /// Execute a named control phase on the persistent instance.
    pub fn control(&mut self, name: &str) -> Result<ExecutionResult, ExecutionError> {
        self.instance.control(name, &mut self.io)
    }

    /// Return the latest values emitted by the program.
    pub fn values(&self) -> &BTreeMap<String, Value> {
        self.instance.values()
    }
}

impl DeviceIo for BusStateIo {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        match &binding.bus {
            Bus::I2c { .. } => self.i2c_transaction(binding, action),
            Bus::Spi { .. } => self.spi_transaction(binding, action),
            _ => Err(format!(
                "no Ozma device IR adapter is available for {:?}",
                binding.bus
            )),
        }
    }

    fn delay_ms(&mut self, milliseconds: u32) -> Result<(), String> {
        // The IR validator bounds cumulative delay. Callers should run this
        // synchronous adapter from a blocking worker so sleeps do not occupy
        // an async executor thread.
        std::thread::sleep(Duration::from_millis(u64::from(milliseconds)));
        Ok(())
    }
}

fn write_message(bytes: Vec<u8>, ten_bit: bool) -> I2cRdwrMessageRequest {
    I2cRdwrMessageRequest {
        address: None,
        ten_bit: Some(ten_bit),
        write: Some(encode_hex(&bytes)),
        read_len: None,
    }
}

fn read_message(length: usize, ten_bit: bool) -> I2cRdwrMessageRequest {
    I2cRdwrMessageRequest {
        address: None,
        ten_bit: Some(ten_bit),
        write: None,
        read_len: Some(length),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buses::{BusConfig, BusError, i2c, spi};
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    struct FakeI2c {
        expected: Vec<i2c::I2cRdwrOp>,
        response: Vec<u8>,
        calls: Arc<Mutex<usize>>,
    }

    impl i2c::I2cBackend for FakeI2c {
        fn detect(&self, _: u16, _: Duration) -> Result<Vec<u8>, BusError> {
            Ok(vec![])
        }
        fn read(&self, _: u16, _: u8, _: &i2c::I2cReadOp, _: bool) -> Result<Vec<u8>, BusError> {
            unreachable!()
        }
        fn write(&self, _: u16, _: u8, _: &i2c::I2cWriteOp, _: bool) -> Result<(), BusError> {
            unreachable!()
        }
        fn rdwr(&self, bus: u16, messages: &[i2c::I2cRdwrOp]) -> Result<Vec<Vec<u8>>, BusError> {
            *self.calls.lock().unwrap() += 1;
            assert_eq!(bus, 1);
            assert_eq!(messages, self.expected);
            Ok(vec![vec![], self.response.clone()])
        }
    }

    struct FakeSpi {
        expected: Option<spi::SpiTransferOp>,
        response: Vec<u8>,
        calls: Arc<Mutex<usize>>,
    }

    impl spi::SpiBackend for FakeSpi {
        fn transfer(&self, device: &Path, op: &spi::SpiTransferOp) -> Result<Vec<u8>, BusError> {
            *self.calls.lock().unwrap() += 1;
            assert_eq!(device, Path::new("/dev/spidev0.0"));
            if let Some(expected) = &self.expected {
                assert_eq!(op, expected);
            }
            Ok(self.response.clone())
        }
    }

    fn test_binding(address: u16) -> BusBinding {
        BusBinding {
            id: "i2c".into(),
            bus: Bus::I2c {
                address,
                ten_bit: false,
            },
        }
    }

    fn test_state(backend: Arc<dyn i2c::I2cBackend>) -> BusState {
        let config = BusConfig::new()
            .with_i2c_allow(&["1:0x40".to_owned()])
            .unwrap();
        BusState::with_backends(
            config,
            backend,
            Arc::new(FakeSpi {
                expected: None,
                response: vec![],
                calls: Arc::new(Mutex::new(0)),
            }),
        )
        .unwrap()
    }

    #[test]
    fn i2c_write_read_uses_allowlisted_rdwr_and_returns_read_bytes() {
        let calls = Arc::new(Mutex::new(0));
        let backend = Arc::new(FakeI2c {
            expected: vec![
                i2c::I2cRdwrOp {
                    address: 0x40,
                    ten_bit: false,
                    kind: i2c::I2cRdwrOpKind::Write(vec![0xe5]),
                },
                i2c::I2cRdwrOp {
                    address: 0x40,
                    ten_bit: false,
                    kind: i2c::I2cRdwrOpKind::Read(3),
                },
            ],
            response: vec![0x80, 0x00, 0xaa],
            calls: Arc::clone(&calls),
        });
        let state = test_state(backend);
        let mut io = BusStateIo::new(state, BTreeMap::from([("i2c".into(), 1)]));
        let value = io
            .perform(
                &test_binding(0x40),
                BusAction::WriteRead {
                    write: vec![0xe5],
                    read_length: 3,
                },
            )
            .unwrap();
        assert_eq!(value, Some(Value::Bytes(vec![0x80, 0x00, 0xaa])));
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    #[test]
    fn i2c_adapter_rejects_unallowlisted_target_before_backend_io() {
        let calls = Arc::new(Mutex::new(0));
        let backend = Arc::new(FakeI2c {
            expected: vec![],
            response: vec![],
            calls: Arc::clone(&calls),
        });
        let state = test_state(backend);
        let mut io = BusStateIo::new(state, BTreeMap::from([("i2c".into(), 1)]));
        let error = io
            .perform(&test_binding(0x41), BusAction::Read { length: 1 })
            .unwrap_err();
        assert!(error.contains("not allowlisted"));
        assert_eq!(*calls.lock().unwrap(), 0);
    }

    #[test]
    fn runner_keeps_program_state_and_requires_initialization() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../../examples/device/si7021.device.json"))
                .unwrap();
        let artifact =
            ozma_device_ir::decode_artifact(&ozma_device_ir::compile(&spec).unwrap()).unwrap();
        let calls = Arc::new(Mutex::new(0));
        let backend = Arc::new(FakeI2c {
            expected: vec![],
            response: vec![],
            calls: Arc::clone(&calls),
        });
        let mut runner = DeviceRunner::new(
            &artifact,
            test_state(backend),
            BTreeMap::from([("i2c".into(), 1)]),
        )
        .unwrap();

        let error = runner.sample().unwrap_err();
        assert!(error.message.contains("initialize"));
        assert_eq!(*calls.lock().unwrap(), 0);
    }

    #[test]
    fn spi_adapter_clocks_response_bytes_and_returns_trailing_bytes() {
        let calls = Arc::new(Mutex::new(0));
        let backend = Arc::new(FakeSpi {
            expected: Some(spi::SpiTransferOp {
                tx: vec![0x9f, 0, 0, 0],
                mode: 3,
                speed_hz: 2_000_000,
                bits: 8,
            }),
            response: vec![0, 0x20, 0x20, 0x17],
            calls: Arc::clone(&calls),
        });
        let config = BusConfig::new()
            .with_i2c_allow(&["1:0x40".to_owned()])
            .unwrap()
            .with_spi_allow(&["/dev/spidev0.0".to_owned()])
            .unwrap();
        let state = BusState::with_backends(
            config,
            Arc::new(FakeI2c {
                expected: vec![],
                response: vec![],
                calls: Arc::new(Mutex::new(0)),
            }),
            backend,
        )
        .unwrap();
        let binding = BusBinding {
            id: "flash".into(),
            bus: Bus::Spi {
                chip_select: "flash-cs".into(),
                mode: 3,
                max_hz: 2_000_000,
            },
        };
        let mut io = BusStateIo::new(state, BTreeMap::new())
            .with_spi_device_paths(BTreeMap::from([("flash".into(), "/dev/spidev0.0".into())]));
        let value = io
            .perform(
                &binding,
                BusAction::SpiTransfer {
                    tx: vec![0x9f],
                    rx_length: 3,
                },
            )
            .unwrap();
        assert_eq!(value, Some(Value::Bytes(vec![0x20, 0x20, 0x17])));
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    #[test]
    fn spi_adapter_rejects_unallowlisted_device_before_backend_io() {
        let calls = Arc::new(Mutex::new(0));
        let config = BusConfig::new()
            .with_i2c_allow(&["1:0x40".to_owned()])
            .unwrap()
            .with_spi_allow(&["/dev/spidev0.0".to_owned()])
            .unwrap();
        let state = BusState::with_backends(
            config,
            Arc::new(FakeI2c {
                expected: vec![],
                response: vec![],
                calls: Arc::new(Mutex::new(0)),
            }),
            Arc::new(FakeSpi {
                expected: None,
                response: vec![],
                calls: Arc::clone(&calls),
            }),
        )
        .unwrap();
        let binding = BusBinding {
            id: "flash".into(),
            bus: Bus::Spi {
                chip_select: "flash-cs".into(),
                mode: 0,
                max_hz: 1_000_000,
            },
        };
        let mut io = BusStateIo::new(state, BTreeMap::new())
            .with_spi_device_paths(BTreeMap::from([("flash".into(), "/dev/spidev1.0".into())]));
        let error = io
            .perform(
                &binding,
                BusAction::SpiTransfer {
                    tx: vec![0x9f],
                    rx_length: 3,
                },
            )
            .unwrap_err();
        assert!(error.contains("not allowlisted"));
        assert_eq!(*calls.lock().unwrap(), 0);
    }
}
