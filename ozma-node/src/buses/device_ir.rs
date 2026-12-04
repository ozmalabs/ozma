// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Adapter from the shared device IR executor to Ozma's allowlisted bus
//! service. Physical bus selection is supplied by the operator/configuration;
//! the device definition names only a logical bus binding.

use super::can::{CanAcceptanceFilter, CanSendRequest, MAX_CLASSIC_DATA_BYTES, MAX_FD_DATA_BYTES};
use super::gpio::{self, GpioPulseRequest, GpioSetRequest};
use super::i2c::{I2cRdwrMessageRequest, I2cRdwrRequest};
use super::pwm::PwmSetRequest;
use super::spi::SpiTransferRequest;
use super::{encode_hex, parse_hex_bytes, BusState};
use crate::serial::{SerialParity, SerialService, SerialWriteRequest};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use ozma_device_ir::{
    Bus, BusAction, BusBinding, CompiledArtifact, DeviceInstance, DeviceIo, ExecutionError,
    ExecutionResult, Parity, Value,
};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// CAN-FD payload lengths must map to a legal DLC value.
const fn can_fd_payload_length_is_valid(length: usize) -> bool {
    length <= 8 || matches!(length, 12 | 16 | 20 | 24 | 32 | 48 | 64)
}
/// Bound one blocking receive operation from a device program.
const MAX_IR_CAN_RECEIVE_TIMEOUT_MS: u32 = 10_000;
const CAN_RECEIVE_POLL_MS: u64 = 5;
const MAX_IR_UART_DATA_BYTES: usize = 64 * 1024;
const MAX_IR_UART_RECEIVE_TIMEOUT_MS: u32 = 10_000;
const UART_RECEIVE_POLL_MS: u64 = 5;
const NSEC_PER_SEC: u64 = 1_000_000_000;

#[derive(Clone)]
pub struct BusStateIo {
    state: BusState,
    i2c_bus_numbers: BTreeMap<String, u16>,
    i2c_addresses: BTreeMap<String, u16>,
    adc_channels: BTreeMap<String, (String, String)>,
    spi_device_paths: BTreeMap<String, String>,
    serial_services: BTreeMap<String, SerialService>,
    uart_cursors: BTreeMap<String, u64>,
    can_cursors: BTreeMap<String, u64>,
}

impl BusStateIo {
    /// Bind a device IR's logical I²C bus IDs to explicitly configured node
    /// bus numbers (for example `"i2c" -> 1`). Address allowlisting remains
    /// enforced by `BusState` for every transaction.
    pub fn new(state: BusState, i2c_bus_numbers: BTreeMap<String, u16>) -> Self {
        Self {
            state,
            i2c_bus_numbers,
            i2c_addresses: BTreeMap::new(),
            adc_channels: BTreeMap::new(),
            spi_device_paths: BTreeMap::new(),
            serial_services: BTreeMap::new(),
            uart_cursors: BTreeMap::new(),
            can_cursors: BTreeMap::new(),
        }
    }

    /// Bind logical SPI IDs to operator-configured device nodes. The
    /// spec's chip-select label is descriptive; this explicit path mapping and
    /// the `BusState` SPI allowlist determine where transfers may go.
    pub fn with_spi_device_paths(mut self, paths: BTreeMap<String, String>) -> Self {
        self.spi_device_paths = paths;
        self
    }

    /// Override IR I²C target addresses after the caller checks each target
    /// against the node allowlist. Address selection stays generic to the
    /// adapter and is not encoded as a device-specific runtime branch.
    pub fn with_i2c_addresses(mut self, addresses: BTreeMap<String, u16>) -> Self {
        self.i2c_addresses = addresses;
        self
    }

    pub fn set_i2c_addresses(&mut self, addresses: BTreeMap<String, u16>) {
        self.i2c_addresses = addresses;
    }

    /// Override logical ADC bindings with an explicit operator-selected IIO
    /// device and channel. BusState still enforces its exact IIO allowlist.
    pub fn with_adc_channels(mut self, channels: BTreeMap<String, (String, String)>) -> Self {
        self.adc_channels = channels;
        self
    }

    pub fn set_adc_channels(&mut self, channels: BTreeMap<String, (String, String)>) {
        self.adc_channels = channels;
    }

    /// Bind logical UART IDs (or interface labels) to operator-configured
    /// serial services. The service owns its validated absolute device path.
    pub fn with_serial_services(mut self, services: BTreeMap<String, SerialService>) -> Self {
        self.set_serial_services(services);
        self
    }

    fn set_serial_services(&mut self, services: BTreeMap<String, SerialService>) {
        self.serial_services = services;
        self.uart_cursors.clear();
    }

    fn uart_service(&self, binding: &BusBinding) -> Result<SerialService, String> {
        let Bus::Uart { interface, .. } = &binding.bus else {
            return Err("UART adapter received a non-UART binding".into());
        };
        self.serial_services
            .get(&binding.id)
            .or_else(|| self.serial_services.get(interface))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "logical UART bus `{}` (interface `{interface}`) is not mapped to an operator-configured serial device",
                    binding.id
                )
            })
    }

    fn validate_uart_settings(binding: &BusBinding, service: &SerialService) -> Result<(), String> {
        let Bus::Uart {
            baud,
            data_bits,
            parity,
            stop_bits,
            ..
        } = &binding.bus
        else {
            return Err("UART adapter received a non-UART binding".into());
        };
        let line = service.status().line;
        let expected_parity = match parity {
            Parity::None => SerialParity::None,
            Parity::Even => SerialParity::Even,
            Parity::Odd => SerialParity::Odd,
        };
        if line.baud_rate != *baud
            || line.data_bits != *data_bits
            || line.parity != expected_parity
            || line.stop_bits != *stop_bits
        {
            return Err(format!(
                "UART binding `{}` line settings do not match the operator-configured serial service",
                binding.id
            ));
        }
        Ok(())
    }

    fn uart_transaction(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        let service = self.uart_service(binding)?;
        Self::validate_uart_settings(binding, &service)?;
        match action {
            BusAction::UartWrite(data) => {
                if data.is_empty() || data.len() > MAX_IR_UART_DATA_BYTES {
                    return Err(format!(
                        "IR UART write length must be between 1 and {MAX_IR_UART_DATA_BYTES} bytes"
                    ));
                }
                let max_write = service.status().limits.max_write_bytes;
                if data.len() > max_write {
                    return Err(format!(
                        "IR UART write length {} exceeds configured serial limit of {max_write} bytes",
                        data.len()
                    ));
                }
                // Establish the receive baseline before sending the command. A
                // fast peripheral may answer before the following read action
                // initializes its cursor; starting at the then-current buffer
                // end would discard that response.
                self.uart_cursors
                    .insert(binding.id.clone(), service.status().buffer.end);
                service
                    .write(SerialWriteRequest {
                        text: None,
                        hex: Some(encode_hex(&data)),
                    })
                    .map_err(|error| error.to_string())?;
                Ok(None)
            }
            BusAction::UartRead { length, timeout_ms } => {
                let length = usize::try_from(length)
                    .map_err(|_| "UART receive length does not fit usize".to_owned())?;
                if length == 0 || length > MAX_IR_UART_DATA_BYTES {
                    return Err(format!(
                        "IR UART receive length must be between 1 and {MAX_IR_UART_DATA_BYTES} bytes"
                    ));
                }
                if timeout_ms == 0 || timeout_ms > MAX_IR_UART_RECEIVE_TIMEOUT_MS {
                    return Err(format!(
                        "IR UART receive timeout must be between 1 and {MAX_IR_UART_RECEIVE_TIMEOUT_MS} ms"
                    ));
                }
                let max_read = service.status().limits.max_read_bytes;
                if length > max_read {
                    return Err(format!(
                        "IR UART receive length {length} exceeds configured serial limit of {max_read} bytes"
                    ));
                }
                let cursor = self
                    .uart_cursors
                    .entry(binding.id.clone())
                    .or_insert_with(|| service.status().buffer.end);
                let cursor_value = *cursor;
                let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
                loop {
                    let response = service
                        .read(Some(length), Some(cursor_value))
                        .map_err(|error| error.to_string())?;
                    if response.dropped {
                        *cursor = response.offset;
                        return Err(format!(
                        "UART receive cursor fell behind the bounded serial buffer (advanced to {})",
                        response.offset
                    ));
                    }
                    if response.bytes >= length {
                        let bytes = BASE64.decode(response.data).map_err(|error| {
                            format!("serial read returned invalid base64: {error}")
                        })?;
                        if bytes.len() != length {
                            return Err(format!(
                                "serial read returned {} bytes; expected {length}",
                                bytes.len()
                            ));
                        }
                        *cursor = response.next;
                        return Ok(Some(Value::Bytes(bytes)));
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out waiting {timeout_ms} ms for {length} UART bytes"
                        ));
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(remaining.min(Duration::from_millis(UART_RECEIVE_POLL_MS)));
                }
            }
            BusAction::UartReadFrame {
                sync_prefix,
                frame_length,
                max_scan_bytes,
                timeout_ms,
            } => {
                let frame_length = usize::try_from(frame_length)
                    .map_err(|_| "UART frame length does not fit usize".to_owned())?;
                let max_scan_bytes = usize::try_from(max_scan_bytes)
                    .map_err(|_| "UART scan limit does not fit usize".to_owned())?;
                if sync_prefix.is_empty()
                    || sync_prefix.len() > 64
                    || frame_length == 0
                    || sync_prefix.len() > frame_length
                {
                    return Err("invalid UART frame prefix or length".into());
                }
                if max_scan_bytes == 0 || max_scan_bytes > 65_536 {
                    return Err("UART frame scan limit must be in 1..=65536 bytes".into());
                }
                if timeout_ms == 0 || timeout_ms > MAX_IR_UART_RECEIVE_TIMEOUT_MS {
                    return Err(format!(
                        "IR UART receive timeout must be between 1 and {MAX_IR_UART_RECEIVE_TIMEOUT_MS} ms"
                    ));
                }
                let total_limit = max_scan_bytes.saturating_add(frame_length);
                if total_limit > MAX_IR_UART_DATA_BYTES {
                    return Err(format!(
                        "UART frame scan plus frame length exceeds {MAX_IR_UART_DATA_BYTES} bytes"
                    ));
                }
                let max_read = service.status().limits.max_read_bytes;
                if total_limit > max_read {
                    return Err(format!(
                        "UART frame scan plus frame length {total_limit} exceeds configured serial limit of {max_read} bytes"
                    ));
                }
                let cursor = self
                    .uart_cursors
                    .entry(binding.id.clone())
                    .or_insert_with(|| service.status().buffer.end);
                let start = *cursor;
                let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
                loop {
                    let response = service
                        .read(Some(total_limit.max(1)), Some(start))
                        .map_err(|error| error.to_string())?;
                    if response.dropped {
                        *cursor = response.offset;
                        return Err(format!(
                            "UART receive cursor fell behind the bounded serial buffer (advanced to {})",
                            response.offset
                        ));
                    }
                    let bytes = BASE64
                        .decode(response.data)
                        .map_err(|error| format!("serial read returned invalid base64: {error}"))?;
                    if bytes.len() != response.bytes {
                        *cursor = response.next;
                        return Err("serial read returned an inconsistent byte count".into());
                    }
                    if let Some(index) = bytes
                        .windows(sync_prefix.len())
                        .position(|window| window == sync_prefix)
                    {
                        if index > max_scan_bytes {
                            *cursor = start.saturating_add(max_scan_bytes as u64);
                            return Err("UART frame sync prefix not found within scan limit".into());
                        }
                        if bytes.len() >= index.saturating_add(frame_length) {
                            *cursor = start.saturating_add((index + frame_length) as u64);
                            return Ok(Some(Value::Bytes(
                                bytes[index..index + frame_length].to_vec(),
                            )));
                        }
                    } else if bytes.len() >= max_scan_bytes.saturating_add(sync_prefix.len()) {
                        *cursor = start.saturating_add(max_scan_bytes as u64);
                        return Err("UART frame sync prefix not found within scan limit".into());
                    }
                    if Instant::now() >= deadline {
                        *cursor = response.next;
                        return Err(format!(
                            "timed out waiting {timeout_ms} ms for a {frame_length}-byte UART frame"
                        ));
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(remaining.min(Duration::from_millis(UART_RECEIVE_POLL_MS)));
                }
            }
            _ => Err("UART adapter does not support this operation kind".into()),
        }
    }

    fn i2c_transaction(
        &self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        let (declared_address, ten_bit) = match &binding.bus {
            Bus::I2c { address, ten_bit } => (*address, *ten_bit),
            _ => return Err("I²C adapter received a non-I²C binding".into()),
        };
        let address = self
            .i2c_addresses
            .get(&binding.id)
            .copied()
            .unwrap_or(declared_address);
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

    fn can_transaction(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        let (interface, extended, data_bitrate) = match &binding.bus {
            Bus::Can {
                interface,
                extended,
                data_bitrate,
                ..
            } => (interface, *extended, *data_bitrate),
            _ => return Err("CAN adapter received a non-CAN binding".into()),
        };
        match action {
            BusAction::CanSend { id, data, fd, brs } => {
                if fd && data_bitrate.is_none() {
                    return Err("CAN-FD operation requires data_bitrate on its bus binding".into());
                }
                if brs && !fd {
                    return Err("CAN BRS requires fd:true".into());
                }
                let max_data_bytes = if fd {
                    MAX_FD_DATA_BYTES
                } else {
                    MAX_CLASSIC_DATA_BYTES
                };
                if data.len() > max_data_bytes {
                    return Err(format!(
                        "IR CAN payload is {} bytes; this frame format is limited to {max_data_bytes} bytes",
                        data.len()
                    ));
                }
                if fd && !can_fd_payload_length_is_valid(data.len()) {
                    return Err(format!(
                        "{} bytes is not a legal CAN-FD payload length",
                        data.len()
                    ));
                }
                self.state
                    .can_send(
                        interface,
                        CanSendRequest {
                            id,
                            extended,
                            data: Some(encode_hex(&data)),
                            rtr: false,
                            dlc: None,
                            fd,
                            brs,
                        },
                    )
                    .map_err(|error| error.to_string())?;
                Ok(None)
            }
            BusAction::CanReceive {
                filter,
                length,
                timeout_ms,
                fd,
            } => {
                if fd && data_bitrate.is_none() {
                    return Err("CAN-FD operation requires data_bitrate on its bus binding".into());
                }
                let max_data_bytes = if fd {
                    MAX_FD_DATA_BYTES
                } else {
                    MAX_CLASSIC_DATA_BYTES
                };
                let length = usize::try_from(length)
                    .map_err(|_| "CAN receive length does not fit usize".to_owned())?;
                if length == 0 || length > max_data_bytes {
                    return Err(format!(
                        "IR CAN receive length must be between 1 and {max_data_bytes} bytes"
                    ));
                }
                if timeout_ms == 0 || timeout_ms > MAX_IR_CAN_RECEIVE_TIMEOUT_MS {
                    return Err(format!(
                        "IR CAN receive timeout must be between 1 and {MAX_IR_CAN_RECEIVE_TIMEOUT_MS} ms"
                    ));
                }
                let acceptance = CanAcceptanceFilter {
                    id: filter.id,
                    mask: filter.mask,
                    extended: filter.extended,
                    inverted: false,
                };
                acceptance.validate().map_err(|error| error.to_string())?;

                let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
                loop {
                    let snapshot = self
                        .state
                        .can_frames(interface, None)
                        .map_err(|error| error.to_string())?;
                    let previous_total = self.can_cursors.get(interface).copied().unwrap_or(0);
                    let new_count = if snapshot.total >= previous_total {
                        snapshot
                            .total
                            .saturating_sub(previous_total)
                            .min(snapshot.frames.len() as u64) as usize
                    } else {
                        snapshot.frames.len()
                    };
                    self.can_cursors.insert(interface.clone(), snapshot.total);
                    let start = snapshot.frames.len().saturating_sub(new_count);
                    for frame in snapshot.frames.iter().skip(start).rev() {
                        if frame.fd != fd || !acceptance.matches(frame) || frame.error || frame.rtr
                        {
                            continue;
                        }
                        let data = parse_hex_bytes(&frame.data, max_data_bytes)
                            .map_err(|error| error.to_string())?;
                        if data.len() > length {
                            return Err(format!(
                                "CAN frame contains {} bytes; requested receive length is {length}",
                                data.len()
                            ));
                        }
                        return Ok(Some(Value::Bytes(data)));
                    }
                    if let Some(error) = snapshot.last_error {
                        return Err(format!("CAN capture failed: {error}"));
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out waiting {timeout_ms} ms for a matching CAN frame"
                        ));
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(remaining.min(Duration::from_millis(CAN_RECEIVE_POLL_MS)));
                }
            }
            _ => Err("CAN adapter does not support this operation kind".into()),
        }
    }

    fn gpio_transaction(
        &self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        let Bus::Gpio { chip, line } = &binding.bus else {
            return Err("GPIO adapter received a non-GPIO binding".into());
        };
        let line_number = *line;
        let line = line.to_string();
        match action {
            BusAction::GpioSet(value) => {
                self.state
                    .gpio_set(
                        chip,
                        &line,
                        GpioSetRequest {
                            value: u8::from(value),
                            pulse: None,
                        },
                    )
                    .map_err(|error| error.to_string())?;
                Ok(None)
            }
            BusAction::GpioPulse { value, duration_ms } => {
                self.state
                    .gpio_set(
                        chip,
                        &line,
                        GpioSetRequest {
                            value: u8::from(value),
                            pulse: Some(GpioPulseRequest {
                                duration_ms: u64::from(duration_ms),
                            }),
                        },
                    )
                    .map_err(|error| error.to_string())?;
                Ok(None)
            }
            BusAction::GpioRead => {
                if self.state.config().gpio.direction(chip, line_number)
                    != Some(gpio::GpioDirection::Input)
                {
                    return Err(
                        "GPIO line is not allowlisted as an input; output lines are write-only"
                            .into(),
                    );
                }
                let detail = self
                    .state
                    .gpio_detail(chip, &line)
                    .map_err(|error| error.to_string())?;
                let value = detail.value.ok_or_else(|| {
                    "GPIO read is only available for an allowlisted input line".to_owned()
                })?;
                Ok(Some(Value::Boolean(value != 0)))
            }
            _ => Err("GPIO adapter does not support this operation kind".into()),
        }
    }

    fn adc_transaction(
        &self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        let Bus::Adc {
            device,
            channel,
            max_samples_per_second,
        } = &binding.bus
        else {
            return Err("ADC adapter received a non-ADC binding".into());
        };
        let BusAction::AdcRead { samples } = action else {
            return Err("ADC adapter does not support this operation kind".into());
        };
        if samples == 0 {
            return Err("ADC sample count must be positive".into());
        }
        if u32::from(samples) > *max_samples_per_second {
            return Err(format!(
                "ADC sample count {samples} exceeds binding limit of {max_samples_per_second} samples per second"
            ));
        }

        // IIO's allowlisted channel API performs one bounded sysfs read. Read
        // the requested number of samples and return their integer average so
        // the IR's integer value model remains deterministic.
        let mut total = 0i128;
        let (device, channel) = self
            .adc_channels
            .get(&binding.id)
            .map(|(device, channel)| (device.as_str(), channel.as_str()))
            .unwrap_or((device.as_str(), channel.as_str()));
        for _ in 0..samples {
            let reading = self
                .state
                .iio_channel(device, channel)
                .map_err(|error| error.to_string())?;
            let value = reading.raw.ok_or_else(|| {
                format!("ADC channel {device}:{channel} did not expose a raw IIO reading")
            })?;
            total = total
                .checked_add(i128::from(value))
                .ok_or_else(|| "ADC sample sum overflowed".to_owned())?;
        }
        let average = total / i128::from(samples);
        let average =
            i64::try_from(average).map_err(|_| "ADC average is out of range".to_owned())?;
        Ok(Some(Value::Integer(average)))
    }

    fn pwm_transaction(
        &self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        let Bus::Pwm {
            device,
            channel,
            max_hz,
        } = &binding.bus
        else {
            return Err("PWM adapter received a non-PWM binding".into());
        };
        let BusAction::PwmSet {
            frequency_hz,
            duty_permille,
        } = action
        else {
            return Err("PWM adapter does not support this operation kind".into());
        };
        if frequency_hz == 0 {
            return Err("PWM frequency must be positive".into());
        }
        if frequency_hz > *max_hz {
            return Err(format!(
                "PWM frequency {frequency_hz} Hz exceeds binding limit of {max_hz} Hz"
            ));
        }
        if duty_permille > 1000 {
            return Err("PWM duty must be between 0 and 1000 permille".into());
        }
        let period_ns = NSEC_PER_SEC / u64::from(frequency_hz);
        if period_ns == 0 {
            return Err("PWM frequency is too high to represent as nanoseconds".into());
        }
        let duty_ns = period_ns * u64::from(duty_permille) / 1000;
        self.state
            .pwm_set(
                device,
                channel,
                PwmSetRequest {
                    period_ns: Some(period_ns),
                    duty_ns: Some(duty_ns),
                    enable: Some(true),
                    polarity: None,
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(None)
    }

    fn onewire_transaction(
        &self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        let Bus::OneWire { bus } = &binding.bus else {
            return Err("1-Wire adapter received a non-1-Wire binding".into());
        };
        if bus.trim().is_empty() {
            return Err("1-Wire binding bus name must not be empty".into());
        }
        let BusAction::OneWireReadTemperature { rom_id } = action else {
            return Err("1-Wire adapter does not support this operation kind".into());
        };
        let device = self
            .state
            .onewire_device(&rom_id)
            .map_err(|error| error.to_string())?;
        if device.crc_valid != Some(true) {
            return Err(format!(
                "1-Wire device {} did not report a valid kernel CRC",
                device.id
            ));
        }
        let temperature = device
            .temperature_millicelsius
            .ok_or_else(|| format!("1-Wire device {} did not report a temperature", device.id))?;
        Ok(Some(Value::Integer(i64::from(temperature))))
    }
}

/// A configured, persistent device-program instance backed by Ozma's bus
/// service. The runner owns the validated spec through its device instance, so
/// a configured sensor can be moved into a long-lived node task.
pub struct DeviceRunner {
    instance: DeviceInstance,
    io: BusStateIo,
}

impl DeviceRunner {
    /// Create a runner for one already-decoded artifact. Bus IDs in the spec
    /// must be mapped to node bus numbers explicitly; target addresses remain
    /// subject to the `BusState` allowlist on every operation.
    pub fn new(
        artifact: &CompiledArtifact,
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

    /// Override IR I²C target addresses using validated operator mappings.
    pub fn with_i2c_addresses(mut self, addresses: BTreeMap<String, u16>) -> Self {
        self.io = self.io.with_i2c_addresses(addresses);
        self
    }

    pub fn set_i2c_addresses(&mut self, addresses: BTreeMap<String, u16>) {
        self.io.set_i2c_addresses(addresses);
    }

    pub fn with_adc_channels(mut self, channels: BTreeMap<String, (String, String)>) -> Self {
        self.io = self.io.with_adc_channels(channels);
        self
    }

    pub fn set_adc_channels(&mut self, channels: BTreeMap<String, (String, String)>) {
        self.io.set_adc_channels(channels);
    }

    /// Bind logical UART IDs to operator-configured serial services.
    pub fn with_serial_services(mut self, services: BTreeMap<String, SerialService>) -> Self {
        self.io = self.io.with_serial_services(services);
        self
    }

    /// Replace the explicitly configured serial service mappings in place.
    pub fn set_serial_services(&mut self, services: BTreeMap<String, SerialService>) {
        self.io.set_serial_services(services);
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

    pub fn control_with_params(
        &mut self,
        name: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<ExecutionResult, ExecutionError> {
        self.instance
            .control_with_params(name, params, &mut self.io)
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
            Bus::Can { .. } => self.can_transaction(binding, action),
            Bus::Uart { .. } => self.uart_transaction(binding, action),
            Bus::Gpio { .. } => self.gpio_transaction(binding, action),
            Bus::Adc { .. } => self.adc_transaction(binding, action),
            Bus::Pwm { .. } => self.pwm_transaction(binding, action),
            Bus::OneWire { .. } => self.onewire_transaction(binding, action),
            Bus::Typec {} => {
                Err("Type-C binding requires the fixed Linux Type-C sysfs adapter".into())
            }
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
    use crate::buses::{can, gpio, i2c, spi, BusConfig, BusError};
    use std::collections::VecDeque;
    use std::fs;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    #[derive(Clone)]
    struct FakeCan {
        sends: Arc<Mutex<Vec<can::CanSendOp>>>,
        frames: Arc<Mutex<VecDeque<can::CanFrameSnapshot>>>,
    }

    impl can::CanBackend for FakeCan {
        fn status(&self, _: &str) -> Result<can::CanLinkStatus, BusError> {
            Ok(can::CanLinkStatus::default())
        }

        fn send(&self, _: &str, op: &can::CanSendOp) -> Result<(), BusError> {
            self.sends.lock().unwrap().push(op.clone());
            Ok(())
        }

        fn frames(&self, _: &str, _: usize, _: usize) -> Result<can::CanFrameSnapshot, BusError> {
            Ok(self.frames.lock().unwrap().pop_front().unwrap_or_default())
        }
    }

    fn can_state(fake: &FakeCan, send: bool) -> BusState {
        let entries = if send {
            vec!["vcan0:send".to_owned()]
        } else {
            vec!["vcan0".to_owned()]
        };
        let config = BusConfig::new()
            .with_can_allow(&entries)
            .expect("valid CAN allowlist");
        BusState::with_all_backends(
            config,
            Arc::new(FakeI2c {
                expected: vec![],
                response: vec![],
                calls: Arc::new(Mutex::new(0)),
            }),
            Arc::new(FakeSpi {
                expected: None,
                response: vec![],
                calls: Arc::new(Mutex::new(0)),
            }),
            Arc::new(gpio::RealGpioBackend::default()),
            Arc::new(fake.clone()),
        )
        .expect("valid bus state")
    }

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

    #[derive(Clone)]
    struct FakeGpio {
        calls: Arc<Mutex<Vec<String>>>,
        value: u8,
    }

    impl gpio::GpioBackend for FakeGpio {
        fn info(&self, chip: &str, line: u32) -> Result<gpio::GpioLineInfo, BusError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("info:{chip}:{line}"));
            Ok(gpio::GpioLineInfo {
                chip: chip.to_owned(),
                line,
                device: format!("/dev/{chip}"),
                available: true,
                kernel_direction: Some(gpio::GpioDirection::Input),
                kernel_name: None,
                consumer: None,
                kernel: false,
                active_low: false,
                open_drain: false,
                open_source: false,
                bias: None,
            })
        }

        fn get(&self, chip: &str, line: u32) -> Result<u8, BusError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("get:{chip}:{line}"));
            Ok(self.value)
        }

        fn set(&self, chip: &str, line: u32, value: u8) -> Result<gpio::GpioSetOutcome, BusError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("set:{chip}:{line}:{value}"));
            Ok(gpio::GpioSetOutcome { value })
        }

        fn pulse(
            &self,
            chip: &str,
            line: u32,
            value: u8,
            duration: Duration,
        ) -> Result<gpio::GpioPulseOutcome, BusError> {
            self.calls.lock().unwrap().push(format!(
                "pulse:{chip}:{line}:{value}:{}",
                duration.as_millis()
            ));
            Ok(gpio::GpioPulseOutcome {
                previous: self.value,
                pulsed: value,
                restored: self.value,
            })
        }
    }

    fn state_with_gpio(config: BusConfig, fake: FakeGpio) -> BusState {
        BusState::with_all_backends(
            config,
            Arc::new(FakeI2c {
                expected: vec![],
                response: vec![],
                calls: Arc::new(Mutex::new(0)),
            }),
            Arc::new(FakeSpi {
                expected: None,
                response: vec![],
                calls: Arc::new(Mutex::new(0)),
            }),
            Arc::new(fake),
            Arc::new(can::RealCanBackend::default()),
        )
        .unwrap()
    }

    fn state_with_config(config: BusConfig) -> BusState {
        BusState::with_all_backends(
            config,
            Arc::new(FakeI2c {
                expected: vec![],
                response: vec![],
                calls: Arc::new(Mutex::new(0)),
            }),
            Arc::new(FakeSpi {
                expected: None,
                response: vec![],
                calls: Arc::new(Mutex::new(0)),
            }),
            Arc::new(gpio::RealGpioBackend::default()),
            Arc::new(can::RealCanBackend::default()),
        )
        .unwrap()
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

    fn uart_binding() -> BusBinding {
        BusBinding {
            id: "uart".into(),
            bus: Bus::Uart {
                interface: "uart0".into(),
                baud: 115_200,
                data_bits: 8,
                parity: Parity::None,
                stop_bits: 1,
            },
        }
    }

    fn unstarted_uart_service() -> SerialService {
        let config = crate::serial::SerialConfig::new(
            "/dev/ozma-device-ir-test-uart",
            115_200,
            8,
            SerialParity::None,
            1,
            Duration::from_millis(100),
        )
        .unwrap();
        SerialService::new(config)
    }

    fn fake_uart_service(bytes: &[u8]) -> SerialService {
        let config = crate::serial::SerialConfig::new(
            "/dev/ozma-device-ir-test-uart",
            115_200,
            8,
            SerialParity::None,
            1,
            Duration::from_millis(100),
        )
        .unwrap();
        SerialService::fake(config, bytes, false)
    }

    fn uart_frame_action(scan: u32, timeout: u32) -> BusAction {
        BusAction::UartReadFrame {
            sync_prefix: vec![0xaa, 0xaa, 0xab],
            frame_length: 5,
            max_scan_bytes: scan,
            timeout_ms: timeout,
        }
    }

    #[test]
    fn uart_frame_scans_noise_with_overlapping_prefix_and_returns_exact_frame() {
        let service = fake_uart_service(&[0x00, 0xaa, 0xaa, 0xaa, 0xab, 1, 2]);
        let mut io = BusStateIo::new(state_with_config(BusConfig::default()), BTreeMap::new())
            .with_serial_services(BTreeMap::from([("uart".into(), service)]));
        io.uart_cursors.insert("uart".into(), 0);
        let frame = io
            .perform(&uart_binding(), uart_frame_action(4, 100))
            .unwrap();
        assert_eq!(frame, Some(Value::Bytes(vec![0xaa, 0xaa, 0xab, 1, 2])));
        assert_eq!(io.uart_cursors.get("uart"), Some(&7));
    }

    #[test]
    fn uart_frame_matches_prefix_split_across_serial_reads() {
        let service = fake_uart_service(&[0, 0xaa, 0xaa]);
        let incoming = service.clone();
        let mut io = BusStateIo::new(state_with_config(BusConfig::default()), BTreeMap::new())
            .with_serial_services(BTreeMap::from([("uart".into(), service)]));
        io.uart_cursors.insert("uart".into(), 0);
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            incoming.push_rx_for_test(&[0xaa, 0xab, 1, 2]);
        });
        let frame = io
            .perform(&uart_binding(), uart_frame_action(4, 500))
            .unwrap();
        writer.join().unwrap();
        assert_eq!(frame, Some(Value::Bytes(vec![0xaa, 0xaa, 0xab, 1, 2])));
    }

    #[test]
    fn uart_frame_scan_overflow_advances_cursor_only_by_scan_budget() {
        let service = fake_uart_service(&[0, 0, 0xaa, 0xaa, 0xab, 1, 2]);
        let mut io = BusStateIo::new(state_with_config(BusConfig::default()), BTreeMap::new())
            .with_serial_services(BTreeMap::from([("uart".into(), service)]));
        io.uart_cursors.insert("uart".into(), 0);
        let error = io
            .perform(&uart_binding(), uart_frame_action(1, 100))
            .unwrap_err();
        assert!(error.contains("not found within scan limit"));
        assert_eq!(io.uart_cursors.get("uart"), Some(&1));
    }

    #[test]
    fn uart_frame_timeout_after_prefix_advances_past_partial_buffer() {
        let service = fake_uart_service(&[0, 0xaa, 0xaa, 0xab, 1]);
        let mut io = BusStateIo::new(state_with_config(BusConfig::default()), BTreeMap::new())
            .with_serial_services(BTreeMap::from([("uart".into(), service)]));
        io.uart_cursors.insert("uart".into(), 0);
        let error = io
            .perform(&uart_binding(), uart_frame_action(4, 1))
            .unwrap_err();
        assert!(error.contains("timed out waiting"));
        assert_eq!(io.uart_cursors.get("uart"), Some(&5));
    }

    #[test]
    fn uart_requires_explicit_operator_service_mapping() {
        let mut io = BusStateIo::new(state_with_config(BusConfig::default()), BTreeMap::new());
        let error = io
            .perform(
                &uart_binding(),
                BusAction::UartRead {
                    length: 1,
                    timeout_ms: 1,
                },
            )
            .unwrap_err();
        assert!(error.contains("not mapped to an operator-configured serial device"));
    }

    #[test]
    fn uart_rejects_unbounded_transfer_and_timeout_before_serial_io() {
        let mut io = BusStateIo::new(state_with_config(BusConfig::default()), BTreeMap::new())
            .with_serial_services(BTreeMap::from([("uart".into(), unstarted_uart_service())]));
        let error = io
            .perform(
                &uart_binding(),
                BusAction::UartRead {
                    length: (MAX_IR_UART_DATA_BYTES as u32) + 1,
                    timeout_ms: 1,
                },
            )
            .unwrap_err();
        assert!(error.contains("between 1 and 65536 bytes"));
        let error = io
            .perform(
                &uart_binding(),
                BusAction::UartRead {
                    length: 1,
                    timeout_ms: MAX_IR_UART_RECEIVE_TIMEOUT_MS + 1,
                },
            )
            .unwrap_err();
        assert!(error.contains("between 1 and 10000 ms"));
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
        assert!(
            error.contains("not allowlisted"),
            "unexpected rejection: {error}"
        );
        assert_eq!(*calls.lock().unwrap(), 0);
    }

    fn gpio_binding(chip: &str, line: u32) -> BusBinding {
        BusBinding {
            id: "gpio".into(),
            bus: Bus::Gpio {
                chip: chip.into(),
                line,
            },
        }
    }

    #[test]
    fn gpio_actions_use_allowlisted_backend_and_return_input_value() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let config = BusConfig::new()
            .with_gpio_allow(&["gpiochip0:3:input".into(), "gpiochip0:4:output".into()])
            .unwrap();
        let mut io = BusStateIo::new(
            state_with_gpio(
                config,
                FakeGpio {
                    calls: Arc::clone(&calls),
                    value: 1,
                },
            ),
            BTreeMap::new(),
        );
        assert_eq!(
            io.perform(&gpio_binding("gpiochip0", 3), BusAction::GpioRead)
                .unwrap(),
            Some(Value::Boolean(true))
        );
        io.perform(&gpio_binding("gpiochip0", 4), BusAction::GpioSet(false))
            .unwrap();
        io.perform(
            &gpio_binding("gpiochip0", 4),
            BusAction::GpioPulse {
                value: true,
                duration_ms: 200,
            },
        )
        .unwrap();
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            [
                "info:gpiochip0:3",
                "get:gpiochip0:3",
                "set:gpiochip0:4:0",
                "pulse:gpiochip0:4:1:200"
            ]
        );
    }

    #[test]
    fn gpio_disallowed_action_is_rejected_before_fake_backend_touch() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let config = BusConfig::new()
            .with_gpio_allow(&["gpiochip0:3:input".into()])
            .unwrap();
        let mut io = BusStateIo::new(
            state_with_gpio(
                config,
                FakeGpio {
                    calls: Arc::clone(&calls),
                    value: 0,
                },
            ),
            BTreeMap::new(),
        );
        let error = io
            .perform(
                &gpio_binding("gpiochip0", 3),
                BusAction::GpioPulse {
                    value: true,
                    duration_ms: 200,
                },
            )
            .unwrap_err();
        assert!(error.contains("allowlisted as input"));
        assert!(calls.lock().unwrap().is_empty());
    }

    fn adc_binding(device: &str, channel: &str, max_samples_per_second: u32) -> BusBinding {
        BusBinding {
            id: "adc".into(),
            bus: Bus::Adc {
                device: device.into(),
                channel: channel.into(),
                max_samples_per_second,
            },
        }
    }

    #[test]
    fn adc_reads_allowlisted_raw_samples_and_bounds_count() {
        let temp = TempDir::new().unwrap();
        let device = temp.path().join("iio:device0");
        fs::create_dir(&device).unwrap();
        fs::write(device.join("in_voltage0_raw"), "123\n").unwrap();
        let config = BusConfig::new()
            .with_iio_root(temp.path())
            .unwrap()
            .with_iio_allow(&["iio:device0:voltage0".into()])
            .unwrap();
        let mut io = BusStateIo::new(state_with_config(config), BTreeMap::new());
        assert_eq!(
            io.perform(
                &adc_binding("iio:device0", "voltage0", 2),
                BusAction::AdcRead { samples: 2 },
            )
            .unwrap(),
            Some(Value::Integer(123))
        );
        let error = io
            .perform(
                &adc_binding("iio:device0", "voltage0", 1),
                BusAction::AdcRead { samples: 2 },
            )
            .unwrap_err();
        assert!(error.contains("exceeds binding limit"));
    }

    #[test]
    fn adc_disallowed_channel_is_rejected_before_sysfs_read() {
        let temp = TempDir::new().unwrap();
        let device = temp.path().join("iio:device0");
        fs::create_dir(&device).unwrap();
        fs::write(device.join("in_voltage0_raw"), "123\n").unwrap();
        let config = BusConfig::new()
            .with_iio_root(temp.path())
            .unwrap()
            .with_iio_allow(&["iio:device0:voltage0".into()])
            .unwrap();
        let mut io = BusStateIo::new(state_with_config(config), BTreeMap::new());
        let error = io
            .perform(
                &adc_binding("iio:device0", "voltage1", 1),
                BusAction::AdcRead { samples: 1 },
            )
            .unwrap_err();
        assert!(error.contains("not allowlisted"));
    }

    // Use the same feature description and reference value as
    // ozma-device-ir/tests/adc_input.rs, but bind it through the node's IIO adapter.
    fn adc_conformance_artifact() -> Vec<u8> {
        let spec = serde_json::from_str(include_str!(
            "../../../examples/device/adc-input.device.json"
        ))
        .unwrap();
        ozma_device_ir::compile(&spec).unwrap()
    }

    #[test]
    fn adc_conformance_matches_reference_on_linux_iio_binding() {
        use crate::device_registry::{load_artifact_file_with_policy, DeviceTrustPolicy};

        let root = TempDir::new().unwrap();
        let device = root.path().join("iio:device7");
        fs::create_dir(&device).unwrap();
        fs::write(device.join("in_voltage2_raw"), "1234\n").unwrap();
        let config = BusConfig::new()
            .with_iio_root(root.path())
            .unwrap()
            .with_iio_allow(&["iio:device7:voltage2".into()])
            .unwrap();
        let package = root.path().join("adc.artifact.json");
        fs::write(&package, adc_conformance_artifact()).unwrap();
        let development = DeviceTrustPolicy {
            require_signature: false,
            ..DeviceTrustPolicy::default()
        };
        let artifact = load_artifact_file_with_policy(&package, &development).unwrap();
        let mut runner = DeviceRunner::new(&artifact, state_with_config(config), BTreeMap::new())
            .unwrap()
            .with_adc_channels(BTreeMap::from([(
                "adc".into(),
                ("iio:device7".into(), "voltage2".into()),
            )]));

        assert!(runner.initialize().unwrap().values.is_empty());
        assert_eq!(
            runner.sample().unwrap().values,
            BTreeMap::from([("raw".into(), Value::Integer(1234))])
        );
    }

    #[test]
    fn adc_conformance_distinguishes_missing_binding_from_denied_operation() {
        let root = TempDir::new().unwrap();
        let device = root.path().join("iio:device0");
        fs::create_dir(&device).unwrap();
        // voltage0 has a reading when denied; voltage1 is allowlisted but absent.
        fs::write(device.join("in_voltage0_raw"), "1234\n").unwrap();
        let config = BusConfig::new()
            .with_iio_root(root.path())
            .unwrap()
            .with_iio_allow(&["iio:device0:voltage1".into()])
            .unwrap();
        let state = state_with_config(config);
        let artifact = ozma_device_ir::decode_artifact(&adc_conformance_artifact()).unwrap();

        for (channel, expected_code) in [
            ("voltage0", "bus.not-allowed"),
            ("voltage1", "bus.unavailable"),
        ] {
            let bus_error = state.iio_channel("iio:device0", channel).unwrap_err();
            assert_eq!(bus_error.code(), expected_code);
            let mut runner = DeviceRunner::new(&artifact, state.clone(), BTreeMap::new())
                .unwrap()
                .with_adc_channels(BTreeMap::from([(
                    "adc".into(),
                    ("iio:device0".into(), channel.into()),
                )]));
            assert!(runner.initialize().unwrap().values.is_empty());

            let execution_error = runner.sample().unwrap_err();
            assert_eq!(execution_error.path, "program.sample[0]");
            assert_eq!(execution_error.message, bus_error.to_string());
            assert!(runner.values().is_empty());
        }
    }

    #[test]
    fn adc_conformance_rejects_incompatible_package_before_execution() {
        use crate::device_registry::{load_artifact_file_with_policy, DeviceTrustPolicy};
        use ozma_device_ir::{decode_artifact, ArtifactError, DEVICE_RUNTIME_ABI};

        let mut artifact = decode_artifact(&adc_conformance_artifact()).unwrap();
        artifact.runtime_abi = DEVICE_RUNTIME_ABI + 1;
        let bytes = serde_json::to_vec(&artifact).unwrap();

        assert!(matches!(
            decode_artifact(&bytes),
            Err(ArtifactError::RuntimeAbi { found, expected })
                if found == DEVICE_RUNTIME_ABI + 1 && expected == DEVICE_RUNTIME_ABI
        ));

        let root = TempDir::new().unwrap();
        let package = root.path().join("adc.artifact.json");
        fs::write(&package, bytes).unwrap();
        let development = DeviceTrustPolicy {
            require_signature: false,
            ..DeviceTrustPolicy::default()
        };
        let error = load_artifact_file_with_policy(&package, &development).unwrap_err();
        assert!(error.contains("device artifact runtime ABI"));
    }

    fn onewire_binding(bus: &str) -> BusBinding {
        BusBinding {
            id: "w1".into(),
            bus: Bus::OneWire { bus: bus.into() },
        }
    }

    #[test]
    fn onewire_temperature_requires_valid_rom_id_and_kernel_crc() {
        let temp = TempDir::new().unwrap();
        let device = temp.path().join("28-000000000001");
        fs::create_dir(&device).unwrap();
        fs::write(device.join("w1_slave"), "aa crc=aa NO\nt=21000\n").unwrap();
        let config = BusConfig::new().with_onewire(temp.path()).unwrap();
        let mut io = BusStateIo::new(state_with_config(config), BTreeMap::new());
        let error = io
            .perform(
                &onewire_binding("sysfs"),
                BusAction::OneWireReadTemperature {
                    rom_id: "28-not-a-rom".into(),
                },
            )
            .unwrap_err();
        assert!(
            error.contains("must be exactly"),
            "unexpected error: {error}"
        );
        let error = io
            .perform(
                &onewire_binding("sysfs"),
                BusAction::OneWireReadTemperature {
                    rom_id: "28-000000000001".into(),
                },
            )
            .unwrap_err();
        assert!(
            error.contains("valid kernel CRC"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn onewire_temperature_returns_millicelsius_and_rejects_unavailable_bus() {
        let temp = TempDir::new().unwrap();
        let device = temp.path().join("28-000000000001");
        fs::create_dir(&device).unwrap();
        fs::write(device.join("w1_slave"), "aa crc=aa YES\nt=21000\n").unwrap();
        let config = BusConfig::new().with_onewire(temp.path()).unwrap();
        let mut io = BusStateIo::new(state_with_config(config), BTreeMap::new());
        assert_eq!(
            io.perform(
                &onewire_binding("sysfs"),
                BusAction::OneWireReadTemperature {
                    rom_id: "28-000000000001".into(),
                },
            )
            .unwrap(),
            Some(Value::Integer(21_000))
        );

        let mut unavailable =
            BusStateIo::new(state_with_config(BusConfig::default()), BTreeMap::new());
        let error = unavailable
            .perform(
                &onewire_binding("sysfs"),
                BusAction::OneWireReadTemperature {
                    rom_id: "28-000000000001".into(),
                },
            )
            .unwrap_err();
        assert!(
            error.contains("no bus protocol is configured"),
            "unexpected error: {error}"
        );
    }

    fn pwm_binding(device: &str, channel: &str, max_hz: u32) -> BusBinding {
        BusBinding {
            id: "pwm".into(),
            bus: Bus::Pwm {
                device: device.into(),
                channel: channel.into(),
                max_hz,
            },
        }
    }

    #[test]
    fn pwm_writes_allowlisted_channel_and_validates_bounds() {
        let temp = TempDir::new().unwrap();
        let channel = temp.path().join("pwmchip0/pwm0");
        fs::create_dir_all(&channel).unwrap();
        fs::write(channel.join("period"), "1000000\n").unwrap();
        fs::write(channel.join("duty_cycle"), "0\n").unwrap();
        fs::write(channel.join("enable"), "0\n").unwrap();
        let config = BusConfig::new()
            .with_pwm_root(temp.path())
            .unwrap()
            .with_pwm_allow(&["pwmchip0:0".into()])
            .unwrap();
        let mut io = BusStateIo::new(state_with_config(config), BTreeMap::new());
        io.perform(
            &pwm_binding("pwmchip0", "0", 2_000),
            BusAction::PwmSet {
                frequency_hz: 1_000,
                duty_permille: 250,
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(channel.join("period")).unwrap().trim(),
            "1000000"
        );
        assert_eq!(
            fs::read_to_string(channel.join("duty_cycle"))
                .unwrap()
                .trim(),
            "250000"
        );
        assert_eq!(
            fs::read_to_string(channel.join("enable")).unwrap().trim(),
            "1"
        );
        let error = io
            .perform(
                &pwm_binding("pwmchip0", "0", 100),
                BusAction::PwmSet {
                    frequency_hz: 101,
                    duty_permille: 1001,
                },
            )
            .unwrap_err();
        assert!(error.contains("exceeds binding limit"));
    }

    #[test]
    fn pwm_disallowed_channel_is_rejected_before_sysfs_write() {
        let temp = TempDir::new().unwrap();
        let chip = temp.path().join("pwmchip0");
        fs::create_dir_all(&chip).unwrap();
        fs::write(chip.join("export"), "").unwrap();
        let config = BusConfig::new()
            .with_pwm_root(temp.path())
            .unwrap()
            .with_pwm_allow(&["pwmchip0:0".into()])
            .unwrap();
        let mut io = BusStateIo::new(state_with_config(config), BTreeMap::new());
        let error = io
            .perform(
                &pwm_binding("pwmchip0", "1", 1_000),
                BusAction::PwmSet {
                    frequency_hz: 1_000,
                    duty_permille: 500,
                },
            )
            .unwrap_err();
        assert!(error.contains("not allowlisted"));
        assert_eq!(fs::read_to_string(chip.join("export")).unwrap(), "");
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

    fn can_binding() -> BusBinding {
        BusBinding {
            id: "can".into(),
            bus: Bus::Can {
                interface: "vcan0".into(),
                bitrate: 500_000,
                extended: false,
                data_bitrate: None,
            },
        }
    }

    #[test]
    fn can_send_uses_allowlisted_interface_and_classic_frame_bounds() {
        let fake = FakeCan {
            sends: Arc::new(Mutex::new(Vec::new())),
            frames: Arc::new(Mutex::new(VecDeque::new())),
        };
        let sends = Arc::clone(&fake.sends);
        let mut io = BusStateIo::new(can_state(&fake, true), BTreeMap::new());
        io.perform(
            &can_binding(),
            BusAction::CanSend {
                id: 0x321,
                data: vec![0x01, 0xa2],
                fd: false,
                brs: false,
            },
        )
        .unwrap();
        assert_eq!(
            sends.lock().unwrap().as_slice(),
            &[can::CanSendOp {
                id: 0x321,
                extended: false,
                rtr: false,
                dlc: 0,
                fd: false,
                brs: false,
                data: vec![0x01, 0xa2],
            }]
        );
    }

    #[test]
    fn can_receive_applies_ir_filter_and_returns_bounded_payload() {
        let fake = FakeCan {
            sends: Arc::new(Mutex::new(Vec::new())),
            frames: Arc::new(Mutex::new(VecDeque::from([can::CanFrameSnapshot {
                frames: vec![can::CanFrameInfo {
                    id: 0x123,
                    extended: false,
                    rtr: false,
                    fd: false,
                    error: false,
                    dlc: 2,
                    bytes: 2,
                    data: "aabb".into(),
                    timestamp_ms: 1,
                }],
                matched: 1,
                dropped: 0,
                total: 1,
                capture_started: true,
                last_error: None,
            }]))),
        };
        let mut io = BusStateIo::new(can_state(&fake, false), BTreeMap::new());
        let value = io
            .perform(
                &can_binding(),
                BusAction::CanReceive {
                    filter: ozma_device_ir::CanFilter {
                        id: 0x120,
                        mask: 0x7f0,
                        extended: false,
                    },
                    length: 2,
                    timeout_ms: 20,
                    fd: false,
                },
            )
            .unwrap();
        assert_eq!(value, Some(Value::Bytes(vec![0xaa, 0xbb])));
    }

    #[test]
    fn can_send_rejects_read_only_and_fd_sized_payloads() {
        let fake = FakeCan {
            sends: Arc::new(Mutex::new(Vec::new())),
            frames: Arc::new(Mutex::new(VecDeque::new())),
        };
        let sends = Arc::clone(&fake.sends);
        let mut io = BusStateIo::new(can_state(&fake, false), BTreeMap::new());
        let error = io
            .perform(
                &can_binding(),
                BusAction::CanSend {
                    id: 1,
                    data: vec![0; 2],
                    fd: false,
                    brs: false,
                },
            )
            .unwrap_err();
        assert!(error.contains("read-only"));
        assert!(sends.lock().unwrap().is_empty());

        let mut io = BusStateIo::new(can_state(&fake, true), BTreeMap::new());
        let error = io
            .perform(
                &can_binding(),
                BusAction::CanSend {
                    id: 1,
                    data: vec![0; 9],
                    fd: false,
                    brs: false,
                },
            )
            .unwrap_err();
        assert!(error.contains("limited to 8 bytes"));
    }

    fn can_fd_binding() -> BusBinding {
        BusBinding {
            id: "canfd".into(),
            bus: Bus::Can {
                interface: "vcan0".into(),
                bitrate: 500_000,
                data_bitrate: Some(2_000_000),
                extended: false,
            },
        }
    }

    #[test]
    fn can_fd_send_preserves_fd_and_brs_flags_and_64_byte_bound() {
        let fake = FakeCan {
            sends: Arc::new(Mutex::new(Vec::new())),
            frames: Arc::new(Mutex::new(VecDeque::new())),
        };
        let sends = Arc::clone(&fake.sends);
        let mut io = BusStateIo::new(can_state(&fake, true), BTreeMap::new());
        io.perform(
            &can_fd_binding(),
            BusAction::CanSend {
                id: 0x321,
                data: vec![0x5a; 64],
                fd: true,
                brs: true,
            },
        )
        .unwrap();
        let sent = sends.lock().unwrap();
        assert_eq!(sent[0].data.len(), 64);
        assert!(sent[0].fd);
        assert!(sent[0].brs);
    }

    #[test]
    fn can_fd_receive_selects_fd_frames_and_accepts_64_bytes() {
        let fake = FakeCan {
            sends: Arc::new(Mutex::new(Vec::new())),
            frames: Arc::new(Mutex::new(VecDeque::from([can::CanFrameSnapshot {
                frames: vec![can::CanFrameInfo {
                    id: 0x123,
                    extended: false,
                    rtr: false,
                    fd: true,
                    error: false,
                    dlc: 15,
                    bytes: 64,
                    data: "ab".repeat(64),
                    timestamp_ms: 1,
                }],
                matched: 1,
                dropped: 0,
                total: 1,
                capture_started: true,
                last_error: None,
            }]))),
        };
        let mut io = BusStateIo::new(can_state(&fake, false), BTreeMap::new());
        let result = io
            .perform(
                &can_fd_binding(),
                BusAction::CanReceive {
                    filter: ozma_device_ir::CanFilter {
                        id: 0x123,
                        mask: 0x7ff,
                        extended: false,
                    },
                    length: 64,
                    timeout_ms: 20,
                    fd: true,
                },
            )
            .unwrap();
        assert_eq!(result, Some(Value::Bytes(vec![0xab; 64])));
    }

    /// Independent SocketCAN simulator check. The generated Device IR artifact
    /// is compiled here, but frame delivery is provided by an existing Linux
    /// vcan interface, not a transcript derived from that artifact.
    ///
    /// Setup: `sudo modprobe vcan; sudo ip link add dev vcan0 type vcan;
    /// sudo ip link set vcan0 mtu 72; sudo ip link set vcan0 up`.
    #[test]
    #[ignore = "requires a live CAN-FD-capable vcan interface; set OZMA_LIVE_CAN_FD_IFACE"]
    fn live_vcan_runs_compiled_can_fd_artifact() {
        let iface = std::env::var("OZMA_LIVE_CAN_FD_IFACE").unwrap_or_else(|_| "vcan0".to_owned());
        let allow = format!("{iface}:send");
        let send_allow = iface.clone();
        let config = BusConfig::new()
            .with_can_allow_and_send(
                std::slice::from_ref(&allow),
                std::slice::from_ref(&send_allow),
            )
            .expect("valid CAN-FD allowlist");
        let state = BusState::new(config).expect("valid bus state");
        let _ = state
            .can_frames(&iface, Some(64))
            .expect("start vcan capture");

        let mut spec: ozma_device_ir::DeviceSpec = serde_json::from_str(include_str!(
            "../../../examples/device/canfd-telemetry.device.json"
        ))
        .expect("valid CAN-FD example");
        if let Bus::Can { interface, .. } = &mut spec.buses[0].bus {
            *interface = iface;
        }
        let artifact = ozma_device_ir::decode_artifact(
            &ozma_device_ir::compile(&spec).expect("compile CAN-FD example"),
        )
        .expect("decode compiled artifact");
        let mut instance =
            ozma_device_ir::DeviceInstance::new(&artifact.spec).expect("valid compiled artifact");
        let mut io = BusStateIo::new(state, BTreeMap::new());
        instance
            .initialize(&mut io)
            .expect("send FD+BRS frame on vcan");
        let output = instance
            .sample(&mut io)
            .expect("receive FD frame from vcan");
        assert_eq!(output.values.get("counter"), Some(&Value::Integer(0x1234)));
    }
}
