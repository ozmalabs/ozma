// SPDX-License-Identifier: AGPL-3.0-only
//! STUN message codec (RFC 5389) and the TURN attributes Ozma uses
//! (RFC 5766/8656).
//!
//! Only the subset needed by the native client is modelled: header, generic
//! attributes, XOR address attributes, error codes, lifetime, permissions and
//! channel data. Unknown attributes are retained so callers can inspect them.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::crypto;

/// STUN magic cookie (`0x2112A442`).
pub const MAGIC_COOKIE: u32 = 0x2112_A442;
/// STUN message header length.
pub const HEADER_LEN: usize = 20;
/// Transaction id length.
pub const TRANSACTION_ID_LEN: usize = 12;
/// XOR constant applied to the FINGERPRINT CRC-32 (RFC 5389 section 15.5).
const FINGERPRINT_XOR: u32 = 0x5354_554E;

/// STUN/TURN attribute types used by this crate.
pub mod attr {
    /// MAPPED-ADDRESS.
    pub const MAPPED_ADDRESS: u16 = 0x0001;
    /// USERNAME.
    pub const USERNAME: u16 = 0x0006;
    /// MESSAGE-INTEGRITY.
    pub const MESSAGE_INTEGRITY: u16 = 0x0008;
    /// MESSAGE-INTEGRITY-SHA256 (RFC 8489 section 14.6).
    pub const MESSAGE_INTEGRITY_SHA256: u16 = 0x001C;
    /// ERROR-CODE.
    pub const ERROR_CODE: u16 = 0x0009;
    /// CHANNEL-NUMBER.
    pub const CHANNEL_NUMBER: u16 = 0x000C;
    /// LIFETIME.
    pub const LIFETIME: u16 = 0x000D;
    /// XOR-PEER-ADDRESS.
    pub const XOR_PEER_ADDRESS: u16 = 0x0012;
    /// DATA.
    pub const DATA: u16 = 0x0013;
    /// REALM.
    pub const REALM: u16 = 0x0014;
    /// NONCE.
    pub const NONCE: u16 = 0x0015;
    /// XOR-RELAYED-ADDRESS.
    pub const XOR_RELAYED_ADDRESS: u16 = 0x0016;
    /// REQUESTED-ADDRESS-FAMILY.
    pub const REQUESTED_ADDRESS_FAMILY: u16 = 0x0017;
    /// REQUESTED-TRANSPORT.
    pub const REQUESTED_TRANSPORT: u16 = 0x0019;
    /// DONT-FRAGMENT.
    pub const DONT_FRAGMENT: u16 = 0x001A;
    /// XOR-MAPPED-ADDRESS.
    pub const XOR_MAPPED_ADDRESS: u16 = 0x0020;
    /// SOFTWARE.
    pub const SOFTWARE: u16 = 0x8022;
    /// FINGERPRINT.
    pub const FINGERPRINT: u16 = 0x8028;
}

/// Message-integrity profile carried by a STUN/TURN message.
///
/// SHA-1 is the default because deployed coturn builds verify it. SHA-256 is
/// an explicit profile: a server that only implements SHA-1 must be reported
/// as unsupported instead of silently falling back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IntegrityProfile {
    /// MESSAGE-INTEGRITY with HMAC-SHA1 (RFC 5389/8489, coturn default).
    #[default]
    Sha1,
    /// MESSAGE-INTEGRITY-SHA256 with HMAC-SHA256 (RFC 8489 section 14.6).
    Sha256,
}

impl IntegrityProfile {
    /// Attribute type used for this profile.
    pub const fn attribute(self) -> u16 {
        match self {
            Self::Sha1 => attr::MESSAGE_INTEGRITY,
            Self::Sha256 => attr::MESSAGE_INTEGRITY_SHA256,
        }
    }

    /// Full (untruncated) attribute value length.
    pub const fn value_len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
        }
    }

    /// Human-readable profile name for errors and logs.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sha1 => "HMAC-SHA1",
            Self::Sha256 => "HMAC-SHA256",
        }
    }
}

impl fmt::Display for IntegrityProfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// STUN/TURN methods carried by the message type field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Method {
    /// Binding (STUN).
    Binding,
    /// Allocate (TURN).
    Allocate,
    /// Refresh (TURN).
    Refresh,
    /// Send indication (TURN).
    Send,
    /// Data indication (TURN).
    Data,
    /// CreatePermission (TURN).
    CreatePermission,
    /// ChannelBind (TURN).
    ChannelBind,
}

impl Method {
    /// Method bits as defined by RFC 5389 section 6.
    pub const fn code(self) -> u16 {
        match self {
            Self::Binding => 0x001,
            Self::Allocate => 0x003,
            Self::Refresh => 0x004,
            Self::Send => 0x006,
            Self::Data => 0x007,
            Self::CreatePermission => 0x008,
            Self::ChannelBind => 0x009,
        }
    }

    /// Decode the method bits from a message type.
    pub const fn from_code(code: u16) -> Option<Self> {
        match code {
            0x001 => Some(Self::Binding),
            0x003 => Some(Self::Allocate),
            0x004 => Some(Self::Refresh),
            0x006 => Some(Self::Send),
            0x007 => Some(Self::Data),
            0x008 => Some(Self::CreatePermission),
            0x009 => Some(Self::ChannelBind),
            _ => None,
        }
    }
}

/// STUN message class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// Request.
    Request,
    /// Indication.
    Indication,
    /// Success response.
    Success,
    /// Error response.
    Error,
}

impl Class {
    const fn bits(self) -> u8 {
        match self {
            Self::Request => 0b00,
            Self::Indication => 0b01,
            Self::Success => 0b10,
            Self::Error => 0b11,
        }
    }

    const fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0b00 => Some(Self::Request),
            0b01 => Some(Self::Indication),
            0b10 => Some(Self::Success),
            0b11 => Some(Self::Error),
            _ => None,
        }
    }
}

/// One STUN attribute, retained raw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    /// Attribute type.
    pub kind: u16,
    /// Attribute value, without padding.
    pub value: Vec<u8>,
}

impl Attribute {
    /// Construct a raw attribute.
    pub fn new(kind: u16, value: impl Into<Vec<u8>>) -> Self {
        Self {
            kind,
            value: value.into(),
        }
    }

    /// Build an XOR address attribute.
    pub fn xor_address(kind: u16, address: SocketAddr, transaction_id: &[u8; 12]) -> Self {
        Self::new(kind, encode_xor_address(address, transaction_id))
    }

    /// Build a plain MAPPED-ADDRESS attribute.
    pub fn mapped_address(address: SocketAddr) -> Self {
        Self::new(attr::MAPPED_ADDRESS, encode_address(address))
    }

    /// Build an ERROR-CODE attribute.
    pub fn error_code(code: u16, reason: &str) -> Self {
        let class = ((code / 100) % 10) as u8;
        let number = (code % 100) as u8;
        let mut value = vec![0, 0, class, number];
        value.extend_from_slice(reason.as_bytes());
        Self::new(attr::ERROR_CODE, value)
    }

    /// Build a LIFETIME attribute.
    pub fn lifetime(seconds: u32) -> Self {
        Self::new(attr::LIFETIME, seconds.to_be_bytes())
    }

    /// Build a REQUESTED-TRANSPORT attribute for UDP (17).
    pub fn requested_transport_udp() -> Self {
        Self::new(attr::REQUESTED_TRANSPORT, [17, 0, 0, 0])
    }

    /// Build a CHANNEL-NUMBER attribute.
    pub fn channel_number(channel: u16) -> Self {
        let mut value = Vec::with_capacity(4);
        value.extend_from_slice(&channel.to_be_bytes());
        value.extend_from_slice(&[0, 0]);
        Self::new(attr::CHANNEL_NUMBER, value)
    }

    /// Build a DATA attribute.
    pub fn data(data: impl AsRef<[u8]>) -> Self {
        Self::new(attr::DATA, data.as_ref())
    }

    /// Build a string attribute (USERNAME, REALM, NONCE, SOFTWARE).
    pub fn text(kind: u16, value: impl AsRef<str>) -> Self {
        Self::new(kind, value.as_ref().as_bytes())
    }

    /// Parse an XOR address attribute.
    pub fn parse_xor_address(&self, transaction_id: &[u8; 12]) -> Option<SocketAddr> {
        if self.kind != attr::XOR_MAPPED_ADDRESS
            && self.kind != attr::XOR_PEER_ADDRESS
            && self.kind != attr::XOR_RELAYED_ADDRESS
        {
            return None;
        }
        decode_xor_address(&self.value, transaction_id)
    }

    /// Parse a plain MAPPED-ADDRESS attribute.
    pub fn parse_mapped_address(&self) -> Option<SocketAddr> {
        if self.kind != attr::MAPPED_ADDRESS {
            return None;
        }
        decode_address(&self.value)
    }

    /// Parse a u16 attribute.
    pub fn as_u16(&self) -> Option<u16> {
        let bytes: [u8; 2] = self.value.get(..2)?.try_into().ok()?;
        Some(u16::from_be_bytes(bytes))
    }

    /// Parse a u32 attribute.
    pub fn as_u32(&self) -> Option<u32> {
        let bytes: [u8; 4] = self.value.get(..4)?.try_into().ok()?;
        Some(u32::from_be_bytes(bytes))
    }

    /// Parse a string attribute.
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.value).ok()
    }
}

/// A decoded STUN message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Message method.
    pub method: Method,
    /// Message class.
    pub class: Class,
    /// 96-bit transaction id.
    pub transaction_id: [u8; TRANSACTION_ID_LEN],
    /// Attributes in wire order.
    pub attributes: Vec<Attribute>,
}

impl Message {
    /// Construct a request with an empty attribute list.
    pub fn request(method: Method, transaction_id: [u8; TRANSACTION_ID_LEN]) -> Self {
        Self {
            method,
            class: Class::Request,
            transaction_id,
            attributes: Vec::new(),
        }
    }

    /// Construct an indication with an empty attribute list.
    pub fn indication(method: Method, transaction_id: [u8; TRANSACTION_ID_LEN]) -> Self {
        Self {
            method,
            class: Class::Indication,
            transaction_id,
            attributes: Vec::new(),
        }
    }

    /// Construct a success response for a request.
    pub fn success(request: &Self) -> Self {
        Self {
            method: request.method,
            class: Class::Success,
            transaction_id: request.transaction_id,
            attributes: Vec::new(),
        }
    }

    /// Construct an error response for a request.
    pub fn error(request: &Self, code: u16, reason: &str) -> Self {
        let mut message = Self {
            method: request.method,
            class: Class::Error,
            transaction_id: request.transaction_id,
            attributes: Vec::new(),
        };
        message.attributes.push(Attribute::error_code(code, reason));
        message
    }

    /// Add an attribute and return `self`.
    pub fn with(mut self, attribute: Attribute) -> Self {
        self.attributes.push(attribute);
        self
    }

    /// Find the first attribute of a type.
    pub fn attribute(&self, kind: u16) -> Option<&Attribute> {
        self.attributes
            .iter()
            .find(|attribute| attribute.kind == kind)
    }

    /// Parse the ERROR-CODE attribute, if present.
    pub fn error_code(&self) -> Option<(u16, String)> {
        let attribute = self.attribute(attr::ERROR_CODE)?;
        let (class, number) = (*attribute.value.get(2)? & 0x07, *attribute.value.get(3)?);
        let code = u16::from(class) * 100 + u16::from(number);
        let reason = attribute
            .value
            .get(4..)
            .map(|bytes| {
                String::from_utf8_lossy(bytes)
                    .trim_end_matches('\0')
                    .to_string()
            })
            .unwrap_or_default();
        Some((code, reason))
    }

    /// Encode without MESSAGE-INTEGRITY.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![0u8; HEADER_LEN];
        let message_type = encode_type(self.method, self.class);
        bytes[0..2].copy_from_slice(&message_type.to_be_bytes());
        // Length is filled after attributes are appended.
        bytes[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
        bytes[8..20].copy_from_slice(&self.transaction_id);
        for attribute in &self.attributes {
            write_attribute(&mut bytes, attribute);
        }
        let length = u16::try_from(bytes.len() - HEADER_LEN).unwrap_or(u16::MAX);
        bytes[2..4].copy_from_slice(&length.to_be_bytes());
        bytes
    }

    /// Encode with a trailing MESSAGE-INTEGRITY computed with `key`.
    ///
    /// Any MESSAGE-INTEGRITY or MESSAGE-INTEGRITY-SHA256 already in the
    /// attribute list is ignored. This is the default HMAC-SHA1 profile.
    pub fn encode_with_integrity(&self, key: &[u8]) -> Vec<u8> {
        self.encode_with_integrity_profile(key, IntegrityProfile::Sha1)
    }

    /// Encode with the selected message-integrity profile.
    ///
    /// `MESSAGE-INTEGRITY` carries HMAC-SHA1 and `MESSAGE-INTEGRITY-SHA256`
    /// carries HMAC-SHA256. The length field used for the HMAC includes the
    /// integrity attribute itself (RFC 8489 section 14.6).
    pub fn encode_with_integrity_profile(
        &self,
        key: &[u8],
        profile: IntegrityProfile,
    ) -> Vec<u8> {
        let mut message = self.clone();
        message.attributes.retain(|attribute| {
            attribute.kind != attr::MESSAGE_INTEGRITY
                && attribute.kind != attr::MESSAGE_INTEGRITY_SHA256
        });
        let mut bytes = message.encode();
        let integrity_offset = bytes.len();
        let attribute_len = 4 + profile.value_len();
        // The length field used for the HMAC includes the integrity attribute
        // even though those bytes are not part of the HMAC input.
        let adjusted =
            u16::try_from(integrity_offset - HEADER_LEN + attribute_len).unwrap_or(u16::MAX);
        bytes[2..4].copy_from_slice(&adjusted.to_be_bytes());
        let mac = match profile {
            IntegrityProfile::Sha1 => {
                crypto::hmac_sha1(key, &bytes[..integrity_offset]).to_vec()
            }
            IntegrityProfile::Sha256 => {
                crypto::hmac_sha256(key, &bytes[..integrity_offset]).to_vec()
            }
        };
        let mut attribute = Vec::with_capacity(attribute_len);
        attribute.extend_from_slice(&profile.attribute().to_be_bytes());
        attribute.extend_from_slice(&(mac.len() as u16).to_be_bytes());
        attribute.extend_from_slice(&mac);
        bytes.extend_from_slice(&attribute);
        bytes
    }

    /// Verify the default HMAC-SHA1 MESSAGE-INTEGRITY in a raw message.
    pub fn verify_integrity(raw: &[u8], key: &[u8]) -> bool {
        Self::verify_integrity_profile(raw, key, IntegrityProfile::Sha1)
    }

    /// Verify the selected MESSAGE-INTEGRITY profile in a raw encoded message.
    ///
    /// The integrity attribute must be the last attribute, or be followed by
    /// exactly one FINGERPRINT attribute. The header length must cover exactly
    /// those bytes: trailing attributes or trailing bytes are rejected, so a
    /// message cannot extend the declared length past the authenticated
    /// prefix. A present FINGERPRINT is verified as well.
    pub fn verify_integrity_profile(
        raw: &[u8],
        key: &[u8],
        profile: IntegrityProfile,
    ) -> bool {
        let Some((end, attributes)) = parse_attributes(raw) else {
            return false;
        };
        if end != raw.len() {
            return false;
        }

        let integrity_kind = profile.attribute();
        let mut integrity = None;
        for (index, attribute) in attributes.iter().enumerate() {
            if attribute.kind != integrity_kind {
                continue;
            }
            if integrity.replace(index).is_some() {
                return false;
            }
        }
        let Some(index) = integrity else {
            return false;
        };
        let message_integrity = attributes[index];
        if message_integrity.value_len() != profile.value_len() {
            return false;
        }

        let fingerprint = match attributes.get(index + 1) {
            None => None,
            Some(attribute)
                if attribute.kind == attr::FINGERPRINT && index + 2 == attributes.len() =>
            {
                Some(*attribute)
            }
            Some(_) => return false,
        };
        let expected_end = fingerprint.map_or(message_integrity.end, |attribute| attribute.end);
        if end != expected_end {
            return false;
        }

        let mut prefix = raw[..message_integrity.offset].to_vec();
        let adjusted = match u16::try_from(
            message_integrity.offset - HEADER_LEN + 4 + profile.value_len(),
        ) {
            Ok(value) => value,
            Err(_) => return false,
        };
        prefix[2..4].copy_from_slice(&adjusted.to_be_bytes());
        let expected = &raw[message_integrity.value_start..message_integrity.value_end];
        let valid = match profile {
            IntegrityProfile::Sha1 => crypto::verify_hmac_sha1(key, &prefix, expected),
            IntegrityProfile::Sha256 => crypto::verify_hmac_sha256(key, &prefix, expected),
        };
        if !valid {
            return false;
        }

        match fingerprint {
            Some(fingerprint) => verify_fingerprint_attribute(raw, fingerprint),
            None => true,
        }
    }

    /// Verify a FINGERPRINT attribute when one is present.
    ///
    /// FINGERPRINT, when used, must be the final attribute. Returns `false`
    /// when the message has no FINGERPRINT or the value does not match.
    pub fn verify_fingerprint(raw: &[u8]) -> bool {
        let Some((end, attributes)) = parse_attributes(raw) else {
            return false;
        };
        if end != raw.len() {
            return false;
        }
        let Some(fingerprint) = attributes.last().copied() else {
            return false;
        };
        if fingerprint.kind != attr::FINGERPRINT {
            return false;
        }
        verify_fingerprint_attribute(raw, fingerprint)
    }

    /// Decode a STUN message.
    pub fn decode(raw: &[u8]) -> std::result::Result<Self, String> {
        if raw.len() < HEADER_LEN {
            return Err("STUN message is shorter than the header".to_string());
        }
        let message_type = u16::from_be_bytes([raw[0], raw[1]]);
        if message_type & 0xC000 != 0 {
            return Err("STUN message type has the two high bits set".to_string());
        }
        let method_code = (message_type & 0x000F)
            | ((message_type & 0x00E0) >> 1)
            | ((message_type & 0x3E00) >> 2);
        let method = Method::from_code(method_code)
            .ok_or_else(|| format!("unsupported STUN method 0x{method_code:04x}"))?;
        let class_bits = ((message_type >> 7) & 0x2) | ((message_type >> 4) & 0x1);
        let class = Class::from_bits(class_bits as u8)
            .ok_or_else(|| "invalid STUN message class".to_string())?;
        let length = usize::from(u16::from_be_bytes([raw[2], raw[3]]));
        if length % 4 != 0 {
            return Err("STUN message length is not a multiple of four".to_string());
        }
        let end = HEADER_LEN
            .checked_add(length)
            .ok_or_else(|| "STUN message length overflow".to_string())?;
        if raw.len() < end {
            return Err("STUN message is truncated".to_string());
        }
        if u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]) != MAGIC_COOKIE {
            return Err("STUN magic cookie is missing".to_string());
        }
        let mut transaction_id = [0u8; TRANSACTION_ID_LEN];
        transaction_id.copy_from_slice(&raw[8..20]);

        let mut attributes = Vec::new();
        let mut offset = HEADER_LEN;
        while offset + 4 <= end {
            let kind = u16::from_be_bytes([raw[offset], raw[offset + 1]]);
            let attribute_len = usize::from(u16::from_be_bytes([raw[offset + 2], raw[offset + 3]]));
            let value_start = offset + 4;
            let value_end = value_start
                .checked_add(attribute_len)
                .ok_or_else(|| "STUN attribute length overflow".to_string())?;
            if value_end > end {
                return Err("STUN attribute overruns the message".to_string());
            }
            let padded_end = value_start
                .checked_add((attribute_len + 3) & !3)
                .ok_or_else(|| "STUN attribute padding overflow".to_string())?;
            if padded_end > end {
                return Err("STUN attribute padding overruns the message".to_string());
            }
            attributes.push(Attribute {
                kind,
                value: raw[value_start..value_end].to_vec(),
            });
            offset = padded_end;
        }
        if offset != end {
            return Err("STUN message has trailing bytes without an attribute".to_string());
        }
        Ok(Self {
            method,
            class,
            transaction_id,
            attributes,
        })
    }
}

/// Encode a message type from method and class.
pub fn encode_type(method: Method, class: Class) -> u16 {
    let method = method.code();
    let class = u16::from(class.bits());
    (method & 0x000F)
        | ((method & 0x0070) << 1)
        | ((method & 0x0F80) << 2)
        | ((class & 0x2) << 7)
        | ((class & 0x1) << 4)
}

fn write_attribute(bytes: &mut Vec<u8>, attribute: &Attribute) {
    let length = u16::try_from(attribute.value.len()).unwrap_or(u16::MAX);
    bytes.extend_from_slice(&attribute.kind.to_be_bytes());
    bytes.extend_from_slice(&length.to_be_bytes());
    bytes.extend_from_slice(&attribute.value);
    while !(bytes.len() - HEADER_LEN).is_multiple_of(4) {
        bytes.push(0);
    }
}

#[derive(Clone, Copy)]
struct RawAttribute {
    kind: u16,
    offset: usize,
    value_start: usize,
    value_end: usize,
    /// Offset just past the attribute and its four-byte padding.
    end: usize,
}

impl RawAttribute {
    fn value_len(self) -> usize {
        self.value_end - self.value_start
    }
}

/// Parse every attribute within the header's declared length. The caller must
/// require `end == raw.len()` to reject trailing bytes.
fn parse_attributes(raw: &[u8]) -> Option<(usize, Vec<RawAttribute>)> {
    if raw.len() < HEADER_LEN {
        return None;
    }
    let length = usize::from(u16::from_be_bytes([raw[2], raw[3]]));
    if length % 4 != 0 {
        return None;
    }
    let end = HEADER_LEN.checked_add(length)?;
    if end > raw.len() {
        return None;
    }
    let mut attributes = Vec::new();
    let mut offset = HEADER_LEN;
    while offset < end {
        if offset + 4 > end {
            return None;
        }
        let kind = u16::from_be_bytes([raw[offset], raw[offset + 1]]);
        let attribute_len = usize::from(u16::from_be_bytes([raw[offset + 2], raw[offset + 3]]));
        let value_start = offset + 4;
        let value_end = value_start.checked_add(attribute_len)?;
        if value_end > end {
            return None;
        }
        let padded_end = value_start.checked_add((attribute_len + 3) & !3)?;
        if padded_end > end {
            return None;
        }
        attributes.push(RawAttribute {
            kind,
            offset,
            value_start,
            value_end,
            end: padded_end,
        });
        offset = padded_end;
    }
    Some((end, attributes))
}

/// Append a FINGERPRINT attribute (RFC 5389 section 15.5) to a fully encoded
/// message, updating the header length. The input is returned unchanged when
/// it cannot carry another eight bytes.
#[cfg(any(test, feature = "test-server"))]
pub(crate) fn append_fingerprint(mut raw: Vec<u8>) -> Vec<u8> {
    if raw.len() < HEADER_LEN {
        return raw;
    }
    let Some(length) = raw
        .len()
        .checked_sub(HEADER_LEN)
        .and_then(|length| length.checked_add(8))
        .and_then(|length| u16::try_from(length).ok())
    else {
        return raw;
    };
    raw[2..4].copy_from_slice(&length.to_be_bytes());
    let fingerprint = crc32_ieee(&raw) ^ FINGERPRINT_XOR;
    raw.extend_from_slice(&attr::FINGERPRINT.to_be_bytes());
    raw.extend_from_slice(&4u16.to_be_bytes());
    raw.extend_from_slice(&fingerprint.to_be_bytes());
    raw
}

fn verify_fingerprint_attribute(raw: &[u8], fingerprint: RawAttribute) -> bool {
    if fingerprint.value_len() != 4 {
        return false;
    }
    let Some(adjusted) = fingerprint
        .offset
        .checked_sub(HEADER_LEN)
        .and_then(|length| length.checked_add(8))
        .and_then(|length| u16::try_from(length).ok())
    else {
        return false;
    };
    let mut prefix = raw[..fingerprint.offset].to_vec();
    prefix[2..4].copy_from_slice(&adjusted.to_be_bytes());
    let expected = crc32_ieee(&prefix) ^ FINGERPRINT_XOR;
    let actual = u32::from_be_bytes(
        raw[fingerprint.value_start..fingerprint.value_end]
            .try_into()
            .expect("fingerprint length checked above"),
    );
    actual == expected
}

/// Bitwise CRC-32 (IEEE 802.3, reflected, polynomial `0xEDB88320`).
fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Encode a TURN ChannelData message, padded to a four-byte boundary.
pub fn encode_channel_data(channel: u16, data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4 + data.len() + 3);
    bytes.extend_from_slice(&channel.to_be_bytes());
    bytes.extend_from_slice(&(data.len() as u16).to_be_bytes());
    bytes.extend_from_slice(data);
    while bytes.len() % 4 != 0 {
        bytes.push(0);
    }
    bytes
}

/// Parse a TURN ChannelData message. Returns the channel and unpadded payload.
pub fn parse_channel_data(raw: &[u8]) -> Option<(u16, &[u8])> {
    if raw.len() < 4 || raw[0] & 0xC0 != 0x40 {
        return None;
    }
    let channel = u16::from_be_bytes([raw[0], raw[1]]);
    if !(0x4000..=0x7FFF).contains(&channel) {
        return None;
    }
    let length = usize::from(u16::from_be_bytes([raw[2], raw[3]]));
    let end = 4usize.checked_add(length)?;
    if end > raw.len() {
        return None;
    }
    Some((channel, &raw[4..end]))
}

fn encode_address(address: SocketAddr) -> Vec<u8> {
    let mut value = Vec::with_capacity(20);
    value.push(0);
    match address.ip() {
        IpAddr::V4(ip) => {
            value.push(0x01);
            value.extend_from_slice(&address.port().to_be_bytes());
            value.extend_from_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            value.push(0x02);
            value.extend_from_slice(&address.port().to_be_bytes());
            value.extend_from_slice(&ip.octets());
        }
    }
    value
}

fn decode_address(value: &[u8]) -> Option<SocketAddr> {
    if value.len() < 4 || value[0] != 0 {
        return None;
    }
    let port = u16::from_be_bytes([value[2], value[3]]);
    match value[1] {
        0x01 if value.len() >= 8 => {
            let ip = Ipv4Addr::new(value[4], value[5], value[6], value[7]);
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 if value.len() >= 20 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&value[4..20]);
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

fn encode_xor_address(address: SocketAddr, transaction_id: &[u8; 12]) -> Vec<u8> {
    let mut value = Vec::with_capacity(20);
    value.push(0);
    match address.ip() {
        IpAddr::V4(ip) => {
            value.push(0x01);
            value.extend_from_slice(&(address.port() ^ 0x2112).to_be_bytes());
            let cookie = MAGIC_COOKIE.to_be_bytes();
            let octets = ip.octets();
            for index in 0..4 {
                value.push(octets[index] ^ cookie[index]);
            }
        }
        IpAddr::V6(ip) => {
            value.push(0x02);
            value.extend_from_slice(&(address.port() ^ 0x2112).to_be_bytes());
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(transaction_id);
            let octets = ip.octets();
            for index in 0..16 {
                value.push(octets[index] ^ mask[index]);
            }
        }
    }
    value
}

fn decode_xor_address(value: &[u8], transaction_id: &[u8; 12]) -> Option<SocketAddr> {
    if value.len() < 4 || value[0] != 0 {
        return None;
    }
    let port = u16::from_be_bytes([value[2], value[3]]) ^ 0x2112;
    let cookie = MAGIC_COOKIE.to_be_bytes();
    match value[1] {
        0x01 if value.len() >= 8 => {
            let ip = Ipv4Addr::new(
                value[4] ^ cookie[0],
                value[5] ^ cookie[1],
                value[6] ^ cookie[2],
                value[7] ^ cookie[3],
            );
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 if value.len() >= 20 => {
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&cookie);
            mask[4..].copy_from_slice(transaction_id);
            let mut octets = [0u8; 16];
            for index in 0..16 {
                octets[index] = value[4 + index] ^ mask[index];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tid() -> [u8; 12] {
        [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
    }

    #[test]
    fn allocate_request_has_the_rfc_type() {
        assert_eq!(encode_type(Method::Allocate, Class::Request), 0x0003);
        assert_eq!(encode_type(Method::Allocate, Class::Success), 0x0103);
        assert_eq!(encode_type(Method::Allocate, Class::Error), 0x0113);
        assert_eq!(encode_type(Method::Send, Class::Indication), 0x0016);
        assert_eq!(encode_type(Method::Data, Class::Indication), 0x0017);
        assert_eq!(
            encode_type(Method::CreatePermission, Class::Request),
            0x0008
        );
        assert_eq!(encode_type(Method::ChannelBind, Class::Request), 0x0009);
        assert_eq!(encode_type(Method::Binding, Class::Success), 0x0101);
    }

    #[test]
    fn request_roundtrips() {
        let message = Message::request(Method::Allocate, tid())
            .with(Attribute::requested_transport_udp())
            .with(Attribute::lifetime(600));
        let raw = message.encode();
        let decoded = Message::decode(&raw).unwrap();
        assert_eq!(decoded, message);
        assert_eq!(raw[4..8], MAGIC_COOKIE.to_be_bytes());
        assert_eq!(raw.len() % 4, 0);
    }

    #[test]
    fn xor_addresses_roundtrip_v4_and_v6() {
        for address in [
            "192.0.2.10:3478".parse().unwrap(),
            "[2001:db8::1]:49152".parse().unwrap(),
        ] {
            let attribute = Attribute::xor_address(attr::XOR_RELAYED_ADDRESS, address, &tid());
            assert_eq!(attribute.parse_xor_address(&tid()), Some(address));
        }
    }

    #[test]
    fn error_code_roundtrips() {
        let message = Message::error(
            &Message::request(Method::Allocate, tid()),
            438,
            "Stale Nonce",
        );
        assert_eq!(message.error_code(), Some((438, "Stale Nonce".to_string())));
    }

    #[test]
    fn channel_data_pads_and_parses() {
        let frame = encode_channel_data(0x4001, b"hello");
        assert_eq!(frame.len() % 4, 0);
        let (channel, data) = parse_channel_data(&frame).unwrap();
        assert_eq!(channel, 0x4001);
        assert_eq!(data, b"hello");
    }

    #[test]
    fn malformed_messages_are_rejected() {
        assert!(Message::decode(&[]).is_err());
        assert!(Message::decode(&[0u8; 19]).is_err());
        // Missing magic cookie.
        let mut raw = Message::request(Method::Binding, tid()).encode();
        raw[4] = 0;
        assert!(Message::decode(&raw).is_err());
        // Attribute length overruns the message.
        let mut raw = vec![0u8; HEADER_LEN + 4];
        raw[0..2].copy_from_slice(&0x0001u16.to_be_bytes());
        raw[2..4].copy_from_slice(&4u16.to_be_bytes());
        raw[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
        raw[20..22].copy_from_slice(&attr::DATA.to_be_bytes());
        raw[22..24].copy_from_slice(&64u16.to_be_bytes());
        assert!(Message::decode(&raw).is_err());
        // Truncated ChannelData is not parsed.
        assert!(parse_channel_data(&[0x40, 0x00, 0x00, 0x08]).is_none());
    }

    #[test]
    fn integrity_covers_the_adjusted_length() {
        let key = b"long-term-key";
        let message = Message::request(Method::Allocate, tid())
            .with(Attribute::text(attr::USERNAME, "alice"))
            .with(Attribute::lifetime(600));
        let raw = message.encode_with_integrity(key);
        assert!(Message::verify_integrity(&raw, key));
        assert!(!Message::verify_integrity(&raw, b"wrong"));

        // A modified attribute invalidates the HMAC.
        let mut tampered = raw.clone();
        tampered[HEADER_LEN + 4] ^= 1;
        assert!(!Message::verify_integrity(&tampered, key));
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }

    fn hex_bytes(value: &str) -> Vec<u8> {
        let compact: String = value.chars().filter(|char| !char.is_whitespace()).collect();
        compact
            .as_bytes()
            .chunks(2)
            .map(|pair| {
                u8::from_str_radix(std::str::from_utf8(pair).expect("ascii test hex"), 16)
                    .expect("valid test hex")
            })
            .collect()
    }

    #[test]
    fn rfc8489_sha256_vector_from_appendix_b_erratum() {
        // RFC 8489 Appendix B.1 as corrected by verified erratum 6268:
        // message length fixed to 0x90, PASSWORD-ALGORITHM added and the
        // MESSAGE-INTEGRITY-SHA256 value recomputed.
        let raw = hex_bytes(
            "0001 0090 2112 a442 78ad 3433 c6ad 72c0 29da 412e
             001e 0020 4a3c f38f ef69 92bd a952 c678 0417 da0f
             2481 9415 569e 60b2 05c4 6e41 407f 1704
             0015 0029 6f62 4d61 744a 6f73 3241 4141 4366 2f2f
             3439 396b 3935 3464 364f 4c33 346f 4c39 4653 5476
             7936 3473 4100 0000
             0014 000b 6578 616d 706c 652e 6f72 6700
             001d 0004 0002 0000
             001c 0020 b5c7 bf00 5b6c 52a2 1c51 c5e8 92f8 1924
             1362 96cb 927c 4314 9309 278c c651 8e65",
        );
        assert_eq!(raw.len(), 164);
        assert_eq!(Message::decode(&raw).unwrap().method, Method::Binding);

        // PASSWORD-ALGORITHM SHA-256 key: SHA-256(username:realm:password).
        use sha2::{Digest as _, Sha256};
        let mut hasher = Sha256::new();
        hasher.update("マトリックス:example.org:TheMatrIX".as_bytes());
        let key: [u8; 32] = hasher.finalize().into();
        assert!(Message::verify_integrity_profile(
            &raw,
            &key,
            IntegrityProfile::Sha256
        ));
        assert!(!Message::verify_integrity_profile(
            &raw,
            &key,
            IntegrityProfile::Sha1
        ));
        assert!(!Message::verify_integrity_profile(
            &raw,
            b"wrong-key",
            IntegrityProfile::Sha256
        ));
    }

    #[test]
    fn sha256_integrity_roundtrips_and_profiles_do_not_mix() {
        let key = b"long-term-key";
        let message = Message::request(Method::Allocate, tid())
            .with(Attribute::text(attr::USERNAME, "alice"))
            .with(Attribute::lifetime(600));
        let raw = message.encode_with_integrity_profile(key, IntegrityProfile::Sha256);
        assert!(Message::verify_integrity_profile(
            &raw,
            key,
            IntegrityProfile::Sha256
        ));
        assert!(!Message::verify_integrity(&raw, key));
        assert!(!Message::verify_integrity_profile(
            &raw,
            key,
            IntegrityProfile::Sha1
        ));

        let sha1 = message.encode_with_integrity(key);
        assert!(Message::verify_integrity(&sha1, key));
        assert!(!Message::verify_integrity_profile(
            &sha1,
            key,
            IntegrityProfile::Sha256
        ));
    }

    #[test]
    fn standalone_fingerprint_verification() {
        let message = Message::request(Method::Binding, tid());
        let raw = append_fingerprint(message.encode());
        assert!(Message::verify_fingerprint(&raw));

        let mut tampered = raw.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(!Message::verify_fingerprint(&tampered));

        assert!(!Message::verify_fingerprint(&message.encode()));
        let mut with_trailing = raw;
        with_trailing.extend_from_slice(&[0, 0, 0, 0]);
        assert!(!Message::verify_fingerprint(&with_trailing));
    }

    #[test]
    fn fingerprint_after_integrity_is_verified() {
        let key = b"long-term-key";
        let message = Message::success(&Message::request(Method::Allocate, tid()))
            .with(Attribute::lifetime(600));
        let raw = append_fingerprint(message.encode_with_integrity(key));
        assert!(Message::verify_integrity(&raw, key));

        let mut tampered = raw.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(!Message::verify_integrity(&tampered, key));

        let mut truncated = raw;
        truncated.truncate(truncated.len() - 4);
        assert!(!Message::verify_integrity(&truncated, key));
    }

    #[test]
    fn success_without_message_integrity_is_rejected() {
        let raw = Message::success(&Message::request(Method::Allocate, tid()))
            .with(Attribute::lifetime(600))
            .encode();
        assert!(!Message::verify_integrity(&raw, b"long-term-key"));
    }

    #[test]
    fn attributes_after_message_integrity_are_rejected() {
        let key = b"long-term-key";
        let message = Message::success(&Message::request(Method::Allocate, tid()))
            .with(Attribute::lifetime(600));
        let mut raw = message.encode_with_integrity(key);

        // Append an attribute and extend the declared length the way a peer
        // trying to smuggle unauthenticated attributes would.
        raw.extend_from_slice(&attr::SOFTWARE.to_be_bytes());
        raw.extend_from_slice(&4u16.to_be_bytes());
        raw.extend_from_slice(b"evil");
        let length = u16::try_from(raw.len() - HEADER_LEN).unwrap();
        raw[2..4].copy_from_slice(&length.to_be_bytes());
        assert!(!Message::verify_integrity(&raw, key));
    }

    #[test]
    fn truncated_or_overlong_header_length_is_rejected() {
        let key = b"long-term-key";
        let message = Message::success(&Message::request(Method::Allocate, tid()))
            .with(Attribute::lifetime(600));
        let raw = message.encode_with_integrity(key);

        // Declared length ends before the MESSAGE-INTEGRITY attribute.
        let mut short = raw.clone();
        let length = u16::try_from(short.len() - HEADER_LEN - 4).unwrap();
        short[2..4].copy_from_slice(&length.to_be_bytes());
        assert!(!Message::verify_integrity(&short, key));

        // Declared length extends past the datagram.
        let mut long = raw;
        let length = u16::try_from(long.len() - HEADER_LEN + 4).unwrap();
        long[2..4].copy_from_slice(&length.to_be_bytes());
        assert!(!Message::verify_integrity(&long, key));
    }
}
