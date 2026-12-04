//! Bounded, ROM-only ESP32 UART bootloader protocol.
//!
//! This deliberately supports the classic ESP32 ROM protocol only. A caller
//! must open the port exclusively and place the chip in download mode before
//! constructing this backend. The transport's configured read timeout bounds
//! each frame read; this module bounds frame size and never retries a command.
use std::io::{Read, Write};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use md5::{Digest as _, Md5};
use sha2::Sha256;

use crate::serial_programmer::{EspSerialBootloader, ObservedTarget, PROGRAM_CHUNK_BYTES};
use ozma_component::update_contract::IdentityAssurance;

const SLIP_END: u8 = 0xc0;
const SLIP_ESC: u8 = 0xdb;
const SLIP_ESC_END: u8 = 0xdc;
const SLIP_ESC_ESC: u8 = 0xdd;
const MAX_FRAME_BYTES: usize = 2048;
const MAX_RESPONSE_FRAMES: usize = 8;
const FLASH_PACKET_BYTES: usize = 1024;
const FLASH_SECTOR_BYTES: usize = 4096;
const CMD_FLASH_BEGIN: u8 = 0x02;
const CMD_FLASH_DATA: u8 = 0x03;
const CMD_SPI_SET_PARAMS: u8 = 0x0b;
const CMD_SYNC: u8 = 0x08;
const CMD_READ_REG: u8 = 0x0a;
const CMD_SPI_ATTACH: u8 = 0x0d;
const CMD_SPI_FLASH_MD5: u8 = 0x13;
const ESP32_MAGIC_REG: u32 = 0x4000_1000;
const ESP32_MAGIC: u32 = 0x00f0_1d83;
const EFUSE_RD_REG_BASE: u32 = 0x3ff5_a000;

struct FlashState {
    total: usize,
    next_offset: usize,
    next_sequence: u32,
    md5: Md5,
    sha256: Sha256,
}

struct Session<T> {
    io: T,
    target: Option<ObservedTarget>,
    flash: Option<FlashState>,
}

/// Owns one serial stream for the lifetime of a programming lease. `T` should
/// be an exclusive serial port configured with a finite read timeout.
pub struct Esp32RomBootloader<T> {
    session: Mutex<Session<T>>,
    flash_capacity: Esp32FlashSize,
}

/// Explicit board flash-capacity policy. The protocol path does not detect
/// the JEDEC flash size; callers must supply a board-sourced capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Esp32FlashSize {
    MiB1,
    MiB2,
    MiB4,
    MiB8,
    MiB16,
    MiB32,
}

impl Esp32FlashSize {
    pub const fn bytes(self) -> u32 {
        match self {
            Self::MiB1 => 1 << 20,
            Self::MiB2 => 2 << 20,
            Self::MiB4 => 4 << 20,
            Self::MiB8 => 8 << 20,
            Self::MiB16 => 16 << 20,
            Self::MiB32 => 32 << 20,
        }
    }
}

/// Serial transport with a configurable read deadline. Deployment must also
/// set a finite write timeout before passing the port in.
pub trait Esp32RomIo: Read + Write + Send {
    fn timeout(&self) -> Duration;
    fn set_timeout(&mut self, timeout: Duration) -> Result<(), String>;
}

impl Esp32RomIo for Box<dyn serialport::SerialPort> {
    fn timeout(&self) -> Duration {
        serialport::SerialPort::timeout(self.as_ref())
    }

    fn set_timeout(&mut self, timeout: Duration) -> Result<(), String> {
        serialport::SerialPort::set_timeout(self.as_mut(), timeout)
            .map_err(|e| format!("set serial timeout: {e}"))
    }
}

impl<T> Esp32RomBootloader<T> {
    pub fn new(io: T, flash_capacity: Esp32FlashSize) -> Self {
        Self {
            session: Mutex::new(Session {
                io,
                target: None,
                flash: None,
            }),
            flash_capacity,
        }
    }
}

impl<T: Esp32RomIo> EspSerialBootloader for Esp32RomBootloader<T> {
    fn identify(&self) -> Result<ObservedTarget, String> {
        let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let mut sync = vec![0x07, 0x07, 0x12, 0x20];
        sync.extend_from_slice(&[0x55; 32]);
        let response = command(&mut session.io, CMD_SYNC, &sync, 0)?;
        check_rom_status(&response.data)?;

        if read_reg(&mut session.io, ESP32_MAGIC_REG)? != ESP32_MAGIC {
            return Err("connected chip is not a supported classic ESP32".into());
        }
        // esptool's ESP32 target implementation reads eFuse words 2 and 1,
        // packs them big-endian, and drops the first two CRC bytes.
        let word2 = read_reg(&mut session.io, EFUSE_RD_REG_BASE + 8)?;
        let word1 = read_reg(&mut session.io, EFUSE_RD_REG_BASE + 4)?;
        let mut mac_words = [0u8; 8];
        mac_words[..4].copy_from_slice(&word2.to_be_bytes());
        mac_words[4..].copy_from_slice(&word1.to_be_bytes());
        let mac = &mac_words[2..8];
        let target = ObservedTarget {
            target_id: format!(
                "esp32-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
            ),
            hardware: "esp32".into(),
            // Read from eFuse through the ROM bootloader, below any
            // application firmware on the chip.
            assurance: IdentityAssurance::HardwareMeasured,
        };
        session.target = Some(target.clone());
        Ok(target)
    }

    fn begin_flash(&self, image_size: usize) -> Result<(), String> {
        if image_size == 0
            || image_size > ozma_component::update_contract::MAX_UPDATE_BYTES as usize
        {
            return Err("image size is outside the signed update contract bounds".into());
        }
        if image_size > self.flash_capacity.bytes() as usize {
            return Err("image exceeds the provisioned ESP32 flash capacity".into());
        }
        let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        if session.target.is_none() {
            return Err("ESP32 identity must be established before flash begin".into());
        }
        let erase_size = image_size
            .checked_add(FLASH_SECTOR_BYTES - 1)
            .ok_or_else(|| "image size overflow".to_owned())?
            / FLASH_SECTOR_BYTES
            * FLASH_SECTOR_BYTES;
        let packet_count = image_size
            .checked_add(FLASH_PACKET_BYTES - 1)
            .ok_or_else(|| "image size overflow".to_owned())?
            / FLASH_PACKET_BYTES;
        let erase_size = u32::try_from(erase_size).map_err(|_| "image too large".to_owned())?;
        let packet_count = u32::try_from(packet_count).map_err(|_| "image too large".to_owned())?;

        // ESP32 ROM requires SPI_ATTACH before flash operations. Legacy mode
        // and connection select are both zero for the default SPI mapping.
        let response = command(&mut session.io, CMD_SPI_ATTACH, &[0; 8], 0)?;
        check_rom_status(&response.data)?;
        let mut flash_parameters = Vec::with_capacity(24);
        for word in [
            0u32,
            self.flash_capacity.bytes(),
            64 * 1024,
            FLASH_SECTOR_BYTES as u32,
            256,
            0xffff,
        ] {
            flash_parameters.extend_from_slice(&word.to_le_bytes());
        }
        let response = command(&mut session.io, CMD_SPI_SET_PARAMS, &flash_parameters, 0)?;
        check_rom_status(&response.data)?;
        let mut params = Vec::with_capacity(16);
        for word in [erase_size, packet_count, FLASH_PACKET_BYTES as u32, 0] {
            params.extend_from_slice(&word.to_le_bytes());
        }
        let response = command(&mut session.io, CMD_FLASH_BEGIN, &params, 0)?;
        check_rom_status(&response.data)?;
        session.flash = Some(FlashState {
            total: image_size,
            next_offset: 0,
            next_sequence: 0,
            md5: Md5::new(),
            sha256: Sha256::new(),
        });
        Ok(())
    }

    fn write_chunk(&self, offset: usize, data: &[u8]) -> Result<(), String> {
        if data.is_empty() || data.len() > PROGRAM_CHUNK_BYTES {
            return Err("program chunk is empty or exceeds the bounded chunk size".into());
        }
        let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let Session { io, flash, .. } = &mut *session;
        let flash = flash
            .as_mut()
            .ok_or_else(|| "flash transfer has not begun".to_owned())?;
        if offset != flash.next_offset
            || offset
                .checked_add(data.len())
                .is_none_or(|end| end > flash.total)
        {
            return Err("flash chunk is out of order or exceeds the signed image".into());
        }
        flash.md5.update(data);
        flash.sha256.update(data);
        for part in data.chunks(FLASH_PACKET_BYTES) {
            let mut block = vec![0xff; FLASH_PACKET_BYTES];
            block[..part.len()].copy_from_slice(part);
            let mut payload = Vec::with_capacity(16 + block.len());
            for word in [block.len() as u32, flash.next_sequence, 0, 0] {
                payload.extend_from_slice(&word.to_le_bytes());
            }
            payload.extend_from_slice(&block);
            let response = command(io, CMD_FLASH_DATA, &payload, flash_checksum(&block))?;
            check_rom_status(&response.data)?;
            flash.next_sequence = flash
                .next_sequence
                .checked_add(1)
                .ok_or_else(|| "flash sequence overflow".to_owned())?;
        }
        flash.next_offset += data.len();
        Ok(())
    }

    fn verify_written_image(&self, expected_sha256: &str) -> Result<(), String> {
        let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
        let flash = session
            .flash
            .as_ref()
            .ok_or_else(|| "flash transfer has not begun".to_owned())?;
        if flash.next_offset != flash.total {
            return Err("flash transfer is incomplete".into());
        }
        let local_sha = lower_hex(&flash.sha256.clone().finalize());
        if local_sha != expected_sha256 {
            return Err("locally written image differs from the signed SHA-256".into());
        }
        let expected_md5 = lower_hex(&flash.md5.clone().finalize());
        let mut params = Vec::with_capacity(16);
        for word in [0u32, flash.total as u32, 0, 0] {
            params.extend_from_slice(&word.to_le_bytes());
        }
        let response = command(&mut session.io, CMD_SPI_FLASH_MD5, &params, 0)?;
        if response.data.len() < 36 {
            return Err("ESP32 ROM returned a short SPI flash MD5 response".into());
        }
        let status_at = response.data.len() - 4;
        let md5_ascii = &response.data[..status_at];
        check_rom_status(&response.data)?;
        if md5_ascii.len() != 32 || !md5_ascii.iter().all(u8::is_ascii_hexdigit) {
            return Err("ESP32 ROM returned malformed MD5 text".into());
        }
        let received = String::from_utf8(md5_ascii.to_ascii_lowercase())
            .map_err(|_| "ESP32 ROM returned non-ASCII MD5".to_owned())?;
        if received != expected_md5 {
            return Err("ESP32 flash MD5 does not match the transferred image".into());
        }
        session.flash = None;
        Ok(())
    }
}

struct Response {
    command: u8,
    value: u32,
    data: Vec<u8>,
}

fn command<T: Esp32RomIo>(
    io: &mut T,
    command: u8,
    data: &[u8],
    checksum: u32,
) -> Result<Response, String> {
    if data.len() > u16::MAX as usize {
        return Err("ESP32 command payload exceeds protocol limit".into());
    }
    let mut packet = Vec::with_capacity(8 + data.len());
    packet.extend_from_slice(&[0, command]);
    packet.extend_from_slice(&(data.len() as u16).to_le_bytes());
    packet.extend_from_slice(&checksum.to_le_bytes());
    packet.extend_from_slice(data);
    let encoded = slip_encode(&packet);
    let timeout = io.timeout();
    if timeout.is_zero() {
        return Err("ESP32 ROM serial transport must have a finite non-zero timeout".into());
    }
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| "ESP32 ROM serial timeout is out of range".to_owned())?;
    io.write_all(&encoded)
        .map_err(|e| format!("serial write: {e}"))?;
    io.flush().map_err(|e| format!("serial flush: {e}"))?;
    // The ROM can emit stale/unrelated but valid responses before the reply
    // matching this request. Each frame read is bounded by the serial port's
    // configured timeout, and this loop bounds the total discarded frames.
    let result = (|| {
        for _ in 0..MAX_RESPONSE_FRAMES {
            let frame = read_slip_frame(io, deadline)?;
            let response = parse_response(&frame)?;
            if response.command == command {
                return Ok(response);
            }
        }
        Err("ESP32 ROM returned no matching response within the frame bound".into())
    })();
    let restored = io.set_timeout(timeout);
    match result {
        Ok(response) => {
            restored?;
            Ok(response)
        }
        Err(error) => {
            let _ = restored;
            Err(error)
        }
    }
}

fn read_reg<T: Esp32RomIo>(io: &mut T, address: u32) -> Result<u32, String> {
    let response = command(io, CMD_READ_REG, &address.to_le_bytes(), 0)?;
    check_rom_status(&response.data)?;
    Ok(response.value)
}

fn parse_response(frame: &[u8]) -> Result<Response, String> {
    if frame.len() < 8 || frame[0] != 1 {
        return Err("malformed ESP32 ROM response header".into());
    }
    let data_len = u16::from_le_bytes([frame[2], frame[3]]) as usize;
    if data_len > MAX_FRAME_BYTES - 8 || frame.len() != 8 + data_len {
        return Err("ESP32 ROM response length is invalid".into());
    }
    Ok(Response {
        command: frame[1],
        value: u32::from_le_bytes(frame[4..8].try_into().expect("header length checked")),
        data: frame[8..].to_vec(),
    })
}

fn check_rom_status(data: &[u8]) -> Result<(), String> {
    if data.len() < 4 {
        return Err("ESP32 ROM response omitted status bytes".into());
    }
    let status = data[data.len() - 4];
    let error = data[data.len() - 3];
    if status != 0 {
        return Err(format!(
            "ESP32 ROM command failed (status {status}, error {error})"
        ));
    }
    Ok(())
}

fn read_slip_frame<T: Esp32RomIo>(io: &mut T, deadline: Instant) -> Result<Vec<u8>, String> {
    let mut frame = Vec::new();
    let mut started = false;
    loop {
        let mut byte = [0u8; 1];
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("ESP32 ROM command response deadline expired".into());
        }
        io.set_timeout(remaining)?;
        io.read_exact(&mut byte)
            .map_err(|e| format!("serial read: {e}"))?;
        match byte[0] {
            SLIP_END if !started => started = true,
            SLIP_END if frame.is_empty() => continue,
            SLIP_END => return slip_decode_body(&frame),
            b if started => {
                frame.push(b);
                if frame.len() > MAX_FRAME_BYTES {
                    return Err("ESP32 ROM SLIP frame exceeds configured bound".into());
                }
            }
            _ => {}
        }
    }
}

fn slip_encode(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 2);
    out.push(SLIP_END);
    for byte in raw {
        match *byte {
            SLIP_END => out.extend_from_slice(&[SLIP_ESC, SLIP_ESC_END]),
            SLIP_ESC => out.extend_from_slice(&[SLIP_ESC, SLIP_ESC_ESC]),
            b => out.push(b),
        }
    }
    out.push(SLIP_END);
    out
}

fn slip_decode_body(encoded: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(encoded.len());
    let mut index = 0;
    while index < encoded.len() {
        match encoded[index] {
            SLIP_ESC => {
                index += 1;
                let escaped = *encoded.get(index).ok_or("truncated ESP32 SLIP escape")?;
                out.push(match escaped {
                    SLIP_ESC_END => SLIP_END,
                    SLIP_ESC_ESC => SLIP_ESC,
                    _ => return Err("invalid ESP32 SLIP escape".into()),
                });
            }
            SLIP_END => return Err("unescaped delimiter inside ESP32 SLIP frame".into()),
            b => out.push(b),
        }
        index += 1;
        if out.len() > MAX_FRAME_BYTES {
            return Err("decoded ESP32 ROM frame exceeds configured bound".into());
        }
    }
    Ok(out)
}

fn flash_checksum(data: &[u8]) -> u32 {
    data.iter().fold(0xef, |checksum, byte| checksum ^ byte) as u32
}

fn lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serial_programmer::{ProgramError, ProgramState, SerialProgrammer, TargetLease};
    use ozma_component::update_contract::{ArtifactType, SignedUpdate, UpdatePayload};
    use ozma_crypto::IdentityKeyPair;
    use std::collections::{BTreeSet, VecDeque};
    use std::sync::atomic::{AtomicBool, Ordering};

    const MAC_WORD2: u32 = 0x1122_3344;
    const MAC_WORD1: u32 = 0x5566_7788;

    struct FakeEsp32 {
        rx: VecDeque<u8>,
        flash: Vec<u8>,
        commands: std::sync::Arc<Mutex<Vec<u8>>>,
        spi_parameters: std::sync::Arc<Mutex<Vec<u8>>>,
        malformed_next: bool,
        bad_md5: bool,
        unrelated_frames: usize,
        timeout: Duration,
    }

    impl FakeEsp32 {
        fn new() -> Self {
            Self {
                rx: VecDeque::new(),
                flash: Vec::new(),
                commands: std::sync::Arc::new(Mutex::new(Vec::new())),
                spi_parameters: std::sync::Arc::new(Mutex::new(Vec::new())),
                malformed_next: false,
                bad_md5: false,
                unrelated_frames: 0,
                timeout: Duration::from_secs(3),
            }
        }
        fn reply(&mut self, command: u8, value: u32, data: &[u8]) {
            while self.unrelated_frames > 0 {
                self.unrelated_frames -= 1;
                let unrelated = response_packet(command.wrapping_add(1), 0, &[0, 0, 0, 0]);
                self.rx.extend(slip_encode(&unrelated));
            }
            let frame = response_packet(command, value, data);
            let encoded = if self.malformed_next {
                self.malformed_next = false;
                vec![SLIP_END, 1, 0xdb, 0x01, SLIP_END]
            } else {
                slip_encode(&frame)
            };
            self.rx.extend(encoded);
        }
    }

    impl Read for FakeEsp32 {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.rx.is_empty() {
                return Ok(0);
            }
            let count = buf.len().min(self.rx.len());
            for item in &mut buf[..count] {
                *item = self.rx.pop_front().unwrap();
            }
            Ok(count)
        }
    }
    impl Write for FakeEsp32 {
        fn write(&mut self, encoded: &[u8]) -> std::io::Result<usize> {
            let request = slip_decode_body(&encoded[1..encoded.len() - 1]).unwrap();
            let command = request[1];
            self.commands.lock().unwrap().push(command);
            let data = &request[8..];
            if command == CMD_SPI_SET_PARAMS {
                *self.spi_parameters.lock().unwrap() = data.to_vec();
            }
            let status = [0, 0, 0, 0];
            match command {
                CMD_SYNC | CMD_SPI_ATTACH | CMD_SPI_SET_PARAMS | CMD_FLASH_BEGIN => {
                    self.reply(command, 0, &status)
                }
                CMD_READ_REG => {
                    let address = u32::from_le_bytes(data[..4].try_into().unwrap());
                    let value = if address == ESP32_MAGIC_REG {
                        ESP32_MAGIC
                    } else if address == EFUSE_RD_REG_BASE + 8 {
                        MAC_WORD2
                    } else if address == EFUSE_RD_REG_BASE + 4 {
                        MAC_WORD1
                    } else {
                        0
                    };
                    self.reply(command, value, &status);
                }
                CMD_FLASH_DATA => {
                    let block_len = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
                    let sequence = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
                    let start = sequence * FLASH_PACKET_BYTES;
                    if self.flash.len() < start + block_len {
                        self.flash.resize(start + block_len, 0xff);
                    }
                    self.flash[start..start + block_len].copy_from_slice(&data[16..16 + block_len]);
                    self.reply(command, 0, &status);
                }
                CMD_SPI_FLASH_MD5 => {
                    let size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
                    let mut body = lower_hex(&Md5::digest(&self.flash[..size])).into_bytes();
                    if self.bad_md5 {
                        body[0] = if body[0] == b'0' { b'1' } else { b'0' };
                    }
                    body.extend_from_slice(&status);
                    self.reply(command, 0, &body);
                }
                _ => return Err(std::io::Error::other("unexpected command")),
            }
            Ok(encoded.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Esp32RomIo for FakeEsp32 {
        fn timeout(&self) -> Duration {
            self.timeout
        }

        fn set_timeout(&mut self, timeout: Duration) -> Result<(), String> {
            self.timeout = timeout;
            Ok(())
        }
    }

    fn response_packet(command: u8, value: u32, data: &[u8]) -> Vec<u8> {
        let mut frame = vec![1, command];
        frame.extend_from_slice(&(data.len() as u16).to_le_bytes());
        frame.extend_from_slice(&value.to_le_bytes());
        frame.extend_from_slice(data);
        frame
    }

    fn signed(image: &[u8], target: &str) -> (SignedUpdate, ozma_component::SigningTrustStore) {
        use sha2::{Digest, Sha256};
        let key = IdentityKeyPair::from_seed(&[77; 32]);
        let payload = UpdatePayload {
            contract_version: 1,
            release_id: "esp32-rom-test".into(),
            operation: "initial_flash".into(),
            flash_method_id: Some("serial_bootloader".into()),
            artifact_type: ArtifactType::FirmwareImage,
            target_id: target.into(),
            compatible_hardware: vec!["esp32".into()],
            artifact_size: image.len() as u64,
            sha256: lower_hex(&Sha256::digest(image)),
            expires_at: 100,
            required_permission: "firmware.flash".into(),
            runtime_abi: None,
            capabilities: Default::default(),
            resource_bindings: Default::default(),
            signature_algorithm: None,
        };
        let mut trust = ozma_component::SigningTrustStore::new();
        trust.insert_ed25519("publisher", key.public_key()).unwrap();
        (SignedUpdate::sign(payload, "publisher".into(), &key), trust)
    }

    fn observed_id() -> String {
        "esp32-334455667788".into()
    }

    #[test]
    fn slip_round_trip_escapes_both_reserved_bytes_and_rejects_bad_escape() {
        let raw = [0, 0xc0, 0xdb, 1];
        let encoded = slip_encode(&raw);
        assert_eq!(
            slip_decode_body(&encoded[1..encoded.len() - 1]).unwrap(),
            raw
        );
        assert!(slip_decode_body(&[0xdb, 0x01]).is_err());
    }

    #[test]
    fn rom_identifies_classic_chip_and_efuse_mac() {
        let loader = Esp32RomBootloader::new(FakeEsp32::new(), Esp32FlashSize::MiB4);
        let target = loader.identify().unwrap();
        assert_eq!(target.target_id, observed_id());
        assert_eq!(target.hardware, "esp32");
    }

    #[test]
    fn bounded_response_loop_skips_unrelated_frames_but_stops_at_limit() {
        let mut fake = FakeEsp32::new();
        fake.unrelated_frames = 2;
        let loader = Esp32RomBootloader::new(fake, Esp32FlashSize::MiB4);
        assert_eq!(loader.identify().unwrap().target_id, observed_id());

        let mut fake = FakeEsp32::new();
        fake.unrelated_frames = MAX_RESPONSE_FRAMES;
        let loader = Esp32RomBootloader::new(fake, Esp32FlashSize::MiB4);
        assert!(loader.identify().unwrap_err().contains("frame bound"));
    }

    #[test]
    fn malformed_response_fails_closed_before_flash_begin() {
        let mut fake = FakeEsp32::new();
        fake.malformed_next = true;
        let programmer = SerialProgrammer::new(
            Esp32RomBootloader::new(fake, Esp32FlashSize::MiB4),
            TargetLease::default(),
        );
        let image = vec![0x3c; 128];
        let (release, keys) = signed(&image, &observed_id());
        let error = programmer.flash(
            &release,
            &keys,
            1,
            &BTreeSet::from(["firmware.flash".into()]),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |_| {},
        );
        assert!(matches!(error, Err(ProgramError::Backend(_))));
    }

    #[test]
    fn signed_wrong_target_is_rejected_before_spi_attach_or_flash_erase() {
        let fake = FakeEsp32::new();
        let commands = fake.commands.clone();
        let programmer = SerialProgrammer::new(
            Esp32RomBootloader::new(fake, Esp32FlashSize::MiB4),
            TargetLease::default(),
        );
        let image = vec![0x3c; 128];
        let (release, keys) = signed(&image, "esp32-000000000000");
        let error = programmer.flash(
            &release,
            &keys,
            1,
            &BTreeSet::from(["firmware.flash".into()]),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |_| {},
        );
        assert!(matches!(error, Err(ProgramError::Update(_))));
        let commands = commands.lock().unwrap();
        assert!(!commands.contains(&CMD_SPI_ATTACH));
        assert!(!commands.contains(&CMD_FLASH_BEGIN));
    }

    #[test]
    fn image_larger_than_provisioned_flash_is_rejected_before_spi_configuration() {
        let fake = FakeEsp32::new();
        let commands = fake.commands.clone();
        let programmer = SerialProgrammer::new(
            Esp32RomBootloader::new(fake, Esp32FlashSize::MiB1),
            TargetLease::default(),
        );
        let image = vec![0x5a; Esp32FlashSize::MiB1.bytes() as usize + 1];
        let (release, keys) = signed(&image, &observed_id());
        let result = programmer.flash(
            &release,
            &keys,
            1,
            &BTreeSet::from(["firmware.flash".into()]),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |_| {},
        );
        assert!(matches!(result, Err(ProgramError::Backend(_))));
        let commands = commands.lock().unwrap();
        assert!(!commands.contains(&CMD_SPI_ATTACH));
        assert!(!commands.contains(&CMD_SPI_SET_PARAMS));
        assert!(!commands.contains(&CMD_FLASH_BEGIN));
    }

    #[test]
    fn transfer_interruption_reports_recovery_required() {
        let fake = FakeEsp32::new();
        let programmer = SerialProgrammer::new(
            Esp32RomBootloader::new(fake, Esp32FlashSize::MiB4),
            TargetLease::default(),
        );
        let image = vec![0x5a; PROGRAM_CHUNK_BYTES + 9];
        let (release, keys) = signed(&image, &observed_id());
        let cancelled = AtomicBool::new(false);
        let mut states = Vec::new();
        let result = programmer.flash(&release, &keys, 1, &BTreeSet::from(["firmware.flash".into()]), &BTreeSet::new(), &image, &cancelled, |state| {
            if matches!(state, ProgramState::Transferring { written, .. } if written == PROGRAM_CHUNK_BYTES) { cancelled.store(true, Ordering::Release); }
            states.push(state);
        });
        assert_eq!(result, Err(ProgramError::Cancelled));
        assert!(states.contains(&ProgramState::RecoveryRequired {
            written: PROGRAM_CHUNK_BYTES
        }));
    }

    #[test]
    fn flash_data_is_checked_by_rom_md5_after_signed_sha256_admission() {
        let fake = FakeEsp32::new();
        let commands = fake.commands.clone();
        let spi_parameters = fake.spi_parameters.clone();
        let programmer = SerialProgrammer::new(
            Esp32RomBootloader::new(fake, Esp32FlashSize::MiB4),
            TargetLease::default(),
        );
        let image = vec![0xa5; PROGRAM_CHUNK_BYTES + 9];
        let (release, keys) = signed(&image, &observed_id());
        let result = programmer.flash(
            &release,
            &keys,
            1,
            &BTreeSet::from(["firmware.flash".into()]),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |_| {},
        );
        assert!(result.is_ok(), "{result:?}");
        let commands = commands.lock().unwrap();
        let attach = commands
            .iter()
            .position(|command| *command == CMD_SPI_ATTACH)
            .unwrap();
        let params = commands
            .iter()
            .position(|command| *command == CMD_SPI_SET_PARAMS)
            .unwrap();
        let begin = commands
            .iter()
            .position(|command| *command == CMD_FLASH_BEGIN)
            .unwrap();
        assert!(attach < params && params < begin);
        let mut expected = Vec::new();
        for word in [0u32, 4 * 1024 * 1024, 64 * 1024, 4 * 1024, 256, 0xffff] {
            expected.extend_from_slice(&word.to_le_bytes());
        }
        assert_eq!(*spi_parameters.lock().unwrap(), expected);
    }

    #[test]
    fn rom_readback_mismatch_fails_and_requires_recovery() {
        let mut fake = FakeEsp32::new();
        fake.bad_md5 = true;
        let programmer = SerialProgrammer::new(
            Esp32RomBootloader::new(fake, Esp32FlashSize::MiB4),
            TargetLease::default(),
        );
        let image = vec![0xa5; 128];
        let (release, keys) = signed(&image, &observed_id());
        let mut states = Vec::new();
        let result = programmer.flash(
            &release,
            &keys,
            1,
            &BTreeSet::from(["firmware.flash".into()]),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |state| states.push(state),
        );
        assert!(matches!(result, Err(ProgramError::Backend(_))));
        assert!(states.contains(&ProgramState::RecoveryRequired {
            written: image.len()
        }));
    }
}
