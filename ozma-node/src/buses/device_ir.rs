// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Adapter from the shared device IR executor to Ozma's allowlisted bus
//! service. Physical bus selection is supplied by the operator/configuration;
//! the device definition names only a logical bus binding.

use super::i2c::{I2cRdwrMessageRequest, I2cRdwrRequest};
use super::{BusState, encode_hex, parse_hex_bytes};
use ozma_device_ir::{Bus, BusAction, BusBinding, DeviceIo, Value};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Clone)]
pub struct BusStateIo {
    state: BusState,
    i2c_bus_numbers: BTreeMap<String, u16>,
}

impl BusStateIo {
    /// Bind a device IR's logical I²C bus IDs to explicitly configured node
    /// bus numbers (for example `"i2c" -> 1`). Address allowlisting remains
    /// enforced by `BusState` for every transaction.
    pub fn new(state: BusState, i2c_bus_numbers: BTreeMap<String, u16>) -> Self {
        Self {
            state,
            i2c_bus_numbers,
        }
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
}

impl DeviceIo for BusStateIo {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        match &binding.bus {
            Bus::I2c { .. } => self.i2c_transaction(binding, action),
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

    struct FakeSpi;
    impl spi::SpiBackend for FakeSpi {
        fn transfer(&self, _: &Path, _: &spi::SpiTransferOp) -> Result<Vec<u8>, BusError> {
            unreachable!()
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
        BusState::with_backends(config, backend, Arc::new(FakeSpi)).unwrap()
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
}
