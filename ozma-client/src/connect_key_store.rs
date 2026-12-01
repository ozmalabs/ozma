// SPDX-License-Identifier: AGPL-3.0-only
//! Protected storage boundary for Connect client device identities.
//!
//! Implementations must use an OS credential store. They must never fall back
//! to config files, environment variables, shell arguments, or logs. The alpha
//! adapter uses Linux Secret Service, macOS Keychain, or Windows Credential
//! Manager, and fails closed when the platform store is unavailable. Linux
//! does not use kernel keyutils, and no platform uses the keyring mock store.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use ozma_mesh::WgPrivateKey;
use ozma_protocol::ApiError;
use ring::signature::{Ed25519KeyPair, KeyPair};
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::connect::{ConnectServiceId, ConnectServiceSessionAudience, ConnectServiceSessionOffer};
use crate::error::codes;

const SECRET_SERVICE_NAME: &str = "io.ozmalabs.ozma-connect.wireguard";
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
const SERVICE_PROOF_SECRET_SERVICE_NAME: &str = "io.ozmalabs.ozma-connect.service-proof";

/// Per-device Ed25519 private key for a separate Connect service proof.
/// Private bytes are never serializable or printable.
pub struct ConnectServiceProofKey {
    pkcs8: Zeroizing<Vec<u8>>,
}

impl ConnectServiceProofKey {
    /// Generate a fresh Ed25519 key using ring's OS-backed secure RNG.
    pub fn generate() -> Result<Self, ApiError> {
        let document = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
            .map_err(|_| proof_key_error("generate service proof key"))?;
        Ok(Self {
            pkcs8: Zeroizing::new(document.as_ref().to_vec()),
        })
    }

    fn from_pkcs8(pkcs8: Vec<u8>) -> Result<Self, ApiError> {
        let pkcs8 = Zeroizing::new(pkcs8);
        Ed25519KeyPair::from_pkcs8(pkcs8.as_slice())
            .map_err(|_| proof_key_error("decode stored service proof key"))?;
        Ok(Self { pkcs8 })
    }

    /// Standard base64 encoding of the raw 32-byte Ed25519 public key.
    pub fn public_key_base64(&self) -> Result<String, ApiError> {
        let key = Ed25519KeyPair::from_pkcs8(self.pkcs8.as_slice())
            .map_err(|_| proof_key_error("read service proof key"))?;
        Ok(BASE64.encode(key.public_key().as_ref()))
    }

    /// Sign a caller-defined, domain-separated proof transcript.
    pub fn sign(&self, transcript: &[u8]) -> Result<[u8; 64], ApiError> {
        let key = Ed25519KeyPair::from_pkcs8(self.pkcs8.as_slice())
            .map_err(|_| proof_key_error("read service proof key"))?;
        key.sign(transcript)
            .as_ref()
            .try_into()
            .map_err(|_| proof_key_error("sign service proof transcript"))
    }

    /// Prove possession of this enrolled key for a one-time service-session
    /// challenge. This binds the signature to the Connect offer tuple and
    /// challenge, but not to a particular DataChannel or DTLS transport.
    pub fn sign_admission_challenge(
        &self,
        offer: &ConnectServiceSessionOffer,
        challenge: [u8; 32],
    ) -> Result<String, ApiError> {
        if offer.contract_version != 1
            || offer.service_id != ConnectServiceId::ControllerUiApi
            || offer.audience != ConnectServiceSessionAudience::ControllerServiceV1
        {
            return Err(crate::error::connect(
                "Connect service-session offer is not valid for admission proof",
            ));
        }

        let session_id = parse_offer_uuid("session_id", &offer.session_id)?;
        let device_id = parse_offer_uuid("device_id", &offer.device_id)?;
        let controller_id = parse_offer_uuid("controller_id", &offer.controller_id)?;
        if offer.service_proof_public_key != self.public_key_base64()? {
            return Err(crate::error::connect(
                "Connect service-session offer does not match the stored proof key",
            ));
        }

        let service_id = b"ozma.controller.ui-api";
        let service_id_len = u16::try_from(service_id.len()).map_err(|_| {
            crate::error::connect("Connect service identifier is too long for admission proof")
        })?;
        let mut transcript = Vec::with_capacity(128);
        transcript.extend_from_slice(b"ozma-controller-service-admission-v1\0");
        transcript.extend_from_slice(session_id.as_bytes());
        transcript.extend_from_slice(device_id.as_bytes());
        transcript.extend_from_slice(controller_id.as_bytes());
        transcript.extend_from_slice(&service_id_len.to_be_bytes());
        transcript.extend_from_slice(service_id);
        transcript.extend_from_slice(&challenge);

        self.sign(&transcript)
            .map(|signature| BASE64.encode(signature))
    }
}

fn parse_offer_uuid(field: &str, value: &str) -> Result<Uuid, ApiError> {
    let parsed = Uuid::parse_str(value).map_err(|_| {
        crate::error::connect(format!(
            "Connect service-session offer contains an invalid {field}"
        ))
    })?;
    if parsed.to_string() != value {
        return Err(crate::error::connect(format!(
            "Connect service-session offer contains a non-canonical {field}"
        )));
    }
    Ok(parsed)
}

impl std::fmt::Debug for ConnectServiceProofKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ConnectServiceProofKey([REDACTED])")
    }
}

fn proof_key_error(operation: &'static str) -> ApiError {
    ApiError::new(
        codes::CLIENT_CONNECT_KEY_STORE,
        format!("Could not {operation} securely."),
    )
}

/// Client key storage backed by the platform's native credential service.
///
/// Linux uses Secret Service, macOS uses Keychain, and Windows uses Credential
/// Manager. Calls are synchronous and should be made from a blocking worker
/// when called by an async application.
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default)]
pub struct SecretServiceConnectDeviceKeyStore;

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
impl SecretServiceConnectDeviceKeyStore {
    fn registration_entry(
        account_id: &str,
        registration_id: &str,
    ) -> Result<keyring::Entry, ApiError> {
        validate_identifier("account_id", account_id)?;
        validate_identifier("registration_id", registration_id)?;
        let user = format!("account:{account_id}:registration:{registration_id}");
        keyring::Entry::new(SECRET_SERVICE_NAME, &user)
            .map_err(|_| store_unavailable("open pending registration"))
    }

    fn device_entry(account_id: &str, device_id: &str) -> Result<keyring::Entry, ApiError> {
        validate_identifier("account_id", account_id)?;
        validate_identifier("device_id", device_id)?;
        let user = format!("account:{account_id}:device:{device_id}");
        keyring::Entry::new(SECRET_SERVICE_NAME, &user)
            .map_err(|_| store_unavailable("open device key"))
    }

    fn proof_registration_entry(
        account_id: &str,
        registration_id: &str,
    ) -> Result<keyring::Entry, ApiError> {
        validate_identifier("account_id", account_id)?;
        validate_identifier("registration_id", registration_id)?;
        keyring::Entry::new(
            SERVICE_PROOF_SECRET_SERVICE_NAME,
            &format!("account:{account_id}:registration:{registration_id}"),
        )
        .map_err(|_| store_unavailable("open pending service proof key"))
    }

    fn proof_device_entry(account_id: &str, device_id: &str) -> Result<keyring::Entry, ApiError> {
        validate_identifier("account_id", account_id)?;
        validate_identifier("device_id", device_id)?;
        keyring::Entry::new(
            SERVICE_PROOF_SECRET_SERVICE_NAME,
            &format!("account:{account_id}:device:{device_id}"),
        )
        .map_err(|_| store_unavailable("open service proof key"))
    }

    fn pending_registration_entry(account_id: &str) -> Result<keyring::Entry, ApiError> {
        validate_identifier("account_id", account_id)?;
        keyring::Entry::new(
            SECRET_SERVICE_NAME,
            &format!("account:{account_id}:pending-registration"),
        )
        .map_err(|_| store_unavailable("open pending-registration locator"))
    }

    fn read(
        entry: &keyring::Entry,
        operation: &'static str,
    ) -> Result<Option<KeyRecord>, ApiError> {
        match entry.get_secret() {
            Ok(bytes) => serde_json::from_slice(&Zeroizing::new(bytes))
                .map(Some)
                .map_err(|_| store_unavailable("decode stored device key")),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(store_unavailable(operation)),
        }
    }

    fn write(entry: &keyring::Entry, record: &KeyRecord) -> Result<(), ApiError> {
        let bytes = Zeroizing::new(
            serde_json::to_vec(record)
                .map_err(|_| store_unavailable("encode device key for storage"))?,
        );
        entry
            .set_secret(bytes.as_slice())
            .map_err(|_| store_unavailable("write device key"))
    }

    fn delete(entry: &keyring::Entry, operation: &'static str) -> Result<(), ApiError> {
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(store_unavailable(operation)),
        }
    }

    fn read_proof(
        entry: &keyring::Entry,
        operation: &'static str,
    ) -> Result<Option<ProofKeyRecord>, ApiError> {
        match entry.get_secret() {
            Ok(bytes) => serde_json::from_slice(&Zeroizing::new(bytes))
                .map(Some)
                .map_err(|_| store_unavailable("decode stored service proof key")),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(store_unavailable(operation)),
        }
    }

    fn write_proof(entry: &keyring::Entry, record: &ProofKeyRecord) -> Result<(), ApiError> {
        let bytes = Zeroizing::new(
            serde_json::to_vec(record)
                .map_err(|_| store_unavailable("encode service proof key for storage"))?,
        );
        entry
            .set_secret(bytes.as_slice())
            .map_err(|_| store_unavailable("write service proof key"))
    }

    fn bind_service_proof_registration(
        account_id: &str,
        registration_id: &str,
        device_id: &str,
    ) -> Result<(), ApiError> {
        let pending = Self::proof_registration_entry(account_id, registration_id)?;
        let bound = Self::proof_device_entry(account_id, device_id)?;
        let Some(record) = Self::read_proof(&pending, "read pending service proof key")? else {
            // Legacy WireGuard-only registrations do not have this key.
            return Ok(());
        };
        if record.version != 1 || record.registration_id != registration_id {
            return Err(store_conflict());
        }
        match Self::read_proof(&bound, "read bound service proof key")? {
            Some(existing) if existing != record => return Err(store_conflict()),
            Some(_) => {}
            None => Self::write_proof(&bound, &record)?,
        }
        Self::delete(&pending, "remove pending service proof key after binding")
    }
}

/// Versioned secret payload held inside the operating system credential store.
/// It intentionally does not implement `Debug` because `private_key` is secret.
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct KeyRecord {
    version: u8,
    registration_id: String,
    private_key: String,
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct ProofKeyRecord {
    version: u8,
    registration_id: String,
    private_key_pkcs8: String,
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
impl Drop for ProofKeyRecord {
    fn drop(&mut self) {
        self.private_key_pkcs8.zeroize();
    }
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
impl ProofKeyRecord {
    fn new(registration_id: &str, key: &ConnectServiceProofKey) -> Self {
        Self {
            version: 1,
            registration_id: registration_id.to_owned(),
            private_key_pkcs8: BASE64.encode(key.pkcs8.as_slice()),
        }
    }

    fn decode(&self) -> Result<ConnectServiceProofKey, ApiError> {
        if self.version != 1 {
            return Err(store_unavailable(
                "read unsupported service proof key record",
            ));
        }
        let bytes = Zeroizing::new(
            BASE64
                .decode(&self.private_key_pkcs8)
                .map_err(|_| store_unavailable("read invalid service proof key record"))?,
        );
        ConnectServiceProofKey::from_pkcs8(bytes.to_vec())
    }
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
impl Drop for KeyRecord {
    fn drop(&mut self) {
        self.private_key.zeroize();
    }
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
impl KeyRecord {
    fn new(registration_id: &str, key: &WgPrivateKey) -> Self {
        Self {
            version: 1,
            registration_id: registration_id.to_owned(),
            private_key: key.to_base64(),
        }
    }

    fn decode(&self) -> Result<WgPrivateKey, ApiError> {
        if self.version != 1 {
            return Err(store_unavailable("read unsupported device key record"));
        }
        WgPrivateKey::from_base64(&self.private_key)
            .map_err(|_| store_unavailable("read invalid device key record"))
    }
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
impl ConnectDeviceKeyStore for SecretServiceConnectDeviceKeyStore {
    fn store_registration_key(
        &self,
        account_id: &str,
        registration_id: &str,
        key: &WgPrivateKey,
    ) -> Result<(), ApiError> {
        let entry = Self::registration_entry(account_id, registration_id)?;
        let record = KeyRecord::new(registration_id, key);
        if let Some(existing) = Self::read(&entry, "read pending device key")? {
            if existing == record {
                Self::pending_registration_entry(account_id)?
                    .set_secret(registration_id.as_bytes())
                    .map_err(|_| store_unavailable("write pending-registration locator"))?;
                return Ok(());
            }
            return Err(store_conflict());
        }
        // Record the non-secret locator first. If interrupted before the key
        // write, the next caller sees a stale locator and can safely start a
        // new registration because no request has reached Connect.
        Self::pending_registration_entry(account_id)?
            .set_secret(registration_id.as_bytes())
            .map_err(|_| store_unavailable("write pending-registration locator"))?;
        Self::write(&entry, &record)
    }

    fn pending_registration_id(&self, account_id: &str) -> Result<Option<String>, ApiError> {
        let entry = Self::pending_registration_entry(account_id)?;
        let bytes = match entry.get_secret() {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(_) => return Err(store_unavailable("read pending-registration locator")),
        };
        let registration_id = std::str::from_utf8(&bytes)
            .map_err(|_| store_unavailable("validate pending-registration locator"))?;
        validate_identifier("registration_id", registration_id)?;
        Ok(Some(registration_id.to_owned()))
    }

    fn bind_registration(
        &self,
        account_id: &str,
        registration_id: &str,
        device_id: &str,
    ) -> Result<(), ApiError> {
        let pending = Self::registration_entry(account_id, registration_id)?;
        let bound = Self::device_entry(account_id, device_id)?;
        let Some(record) = Self::read(&pending, "read pending device key")? else {
            return match Self::read(&bound, "read bound device key")? {
                Some(existing) if existing.registration_id == registration_id => {
                    Self::bind_service_proof_registration(account_id, registration_id, device_id)?;
                    self.clear_pending_registration(account_id, registration_id)
                }
                _ => Err(store_conflict()),
            };
        };
        if record.version != 1 || record.registration_id != registration_id {
            return Err(store_conflict());
        }
        match Self::read(&bound, "read bound device key")? {
            Some(existing) if existing != record => return Err(store_conflict()),
            Some(_) => {}
            None => Self::write(&bound, &record)?,
        }
        Self::bind_service_proof_registration(account_id, registration_id, device_id)?;
        // If deletion fails, both records remain and a retry can finish binding.
        Self::delete(&pending, "remove pending device key after binding")?;
        self.clear_pending_registration(account_id, registration_id)
    }

    fn load_registration_key(
        &self,
        account_id: &str,
        registration_id: &str,
    ) -> Result<Option<WgPrivateKey>, ApiError> {
        let entry = Self::registration_entry(account_id, registration_id)?;
        Self::read(&entry, "read pending registration key")?
            .map(|record| {
                if record.registration_id != registration_id {
                    return Err(store_conflict());
                }
                record.decode()
            })
            .transpose()
    }

    fn load(&self, account_id: &str, device_id: &str) -> Result<Option<WgPrivateKey>, ApiError> {
        let entry = Self::device_entry(account_id, device_id)?;
        Self::read(&entry, "read device key")?
            .map(|record| record.decode())
            .transpose()
    }

    fn remove(&self, account_id: &str, device_id: &str) -> Result<(), ApiError> {
        let entry = Self::device_entry(account_id, device_id)?;
        Self::delete(&entry, "remove device key")?;
        let proof = Self::proof_device_entry(account_id, device_id)?;
        Self::delete(&proof, "remove service proof key")
    }

    fn remove_registration(&self, account_id: &str, registration_id: &str) -> Result<(), ApiError> {
        let entry = Self::registration_entry(account_id, registration_id)?;
        Self::delete(&entry, "remove pending device key")?;
        let proof = Self::proof_registration_entry(account_id, registration_id)?;
        Self::delete(&proof, "remove pending service proof key")?;
        self.clear_pending_registration(account_id, registration_id)
    }

    fn store_registration_service_proof_key(
        &self,
        account_id: &str,
        registration_id: &str,
        key: &ConnectServiceProofKey,
    ) -> Result<bool, ApiError> {
        let entry = Self::proof_registration_entry(account_id, registration_id)?;
        let record = ProofKeyRecord::new(registration_id, key);
        match Self::read_proof(&entry, "read pending service proof key")? {
            Some(existing) if existing == record => Ok(true),
            Some(_) => Err(store_conflict()),
            None => {
                Self::write_proof(&entry, &record)?;
                Ok(true)
            }
        }
    }

    fn load_registration_service_proof_key(
        &self,
        account_id: &str,
        registration_id: &str,
    ) -> Result<Option<ConnectServiceProofKey>, ApiError> {
        let entry = Self::proof_registration_entry(account_id, registration_id)?;
        Self::read_proof(&entry, "read pending service proof key")?
            .map(|record| {
                if record.registration_id != registration_id {
                    return Err(store_conflict());
                }
                record.decode()
            })
            .transpose()
    }

    fn load_service_proof_key(
        &self,
        account_id: &str,
        device_id: &str,
    ) -> Result<Option<ConnectServiceProofKey>, ApiError> {
        let entry = Self::proof_device_entry(account_id, device_id)?;
        Self::read_proof(&entry, "read service proof key")?
            .map(|record| record.decode())
            .transpose()
    }
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
impl SecretServiceConnectDeviceKeyStore {
    fn clear_pending_registration(
        &self,
        account_id: &str,
        registration_id: &str,
    ) -> Result<(), ApiError> {
        let entry = Self::pending_registration_entry(account_id)?;
        let current = match entry.get_secret() {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(keyring::Error::NoEntry) => return Ok(()),
            Err(_) => return Err(store_unavailable("read pending-registration locator")),
        };
        if current.as_slice() == registration_id.as_bytes() {
            Self::delete(&entry, "remove pending-registration locator")?;
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn validate_identifier(field: &'static str, value: &str) -> Result<(), ApiError> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(ApiError::new(
            codes::CLIENT_CONNECT_KEY_STORE,
            format!("Connect key store received an invalid {field}."),
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn store_unavailable(operation: &'static str) -> ApiError {
    ApiError::new(
        codes::CLIENT_CONNECT_KEY_STORE,
        format!("The OS credential service could not {operation}."),
    )
    .with_remediation(store_remediation())
}

#[cfg(target_os = "linux")]
fn store_remediation() -> &'static str {
    "Unlock GNOME Keyring or KWallet and ensure a user D-Bus session is available."
}

#[cfg(target_os = "windows")]
fn store_remediation() -> &'static str {
    "Ensure the Windows user profile and Credential Manager are available."
}

#[cfg(target_os = "macos")]
fn store_remediation() -> &'static str {
    "Ensure the user's login Keychain is available and unlocked."
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn store_conflict() -> ApiError {
    ApiError::new(
        codes::CLIENT_CONNECT_KEY_STORE,
        "The local Connect device identity conflicts with an existing key-store entry.",
    )
}

/// Stores Connect's distinct WireGuard and service-proof private keys before
/// and after device enrollment.
///
/// The caller creates a stable registration ID before calling Connect, then
/// persists the new key with [`Self::store_registration_key`]. After Connect
/// returns its server-generated device ID, the caller binds the registration
/// ID to that ID. Implementations must make `bind_registration` retry-safe and
/// idempotent for the same pair; conflicting bindings must fail closed.
/// Native credential stores have no cross-entry transaction, so a crash can
/// leave both the pending and bound credential until cleanup retries.
/// Implementations that report successful proof-key storage must move that
/// key with `bind_registration`, remove it from `remove` and
/// `remove_registration`, and preserve it on ambiguous enrollment failures.
///
/// Account IDs are included so one account cannot select another account's
/// identity. Implementations must validate identifiers before using them as
/// credential-store attributes. Enrollment must not begin unless
/// `store_registration_key` has succeeded. Service-proof storage may be
/// unsupported; in that case callers omit the proof public key and the device
/// remains ineligible for service-session offers.
pub trait ConnectDeviceKeyStore: Send + Sync {
    /// Persist a generated key using a caller-generated stable registration ID.
    fn store_registration_key(
        &self,
        account_id: &str,
        registration_id: &str,
        key: &WgPrivateKey,
    ) -> Result<(), ApiError>;

    /// Persist a distinct Ed25519 service-proof key under the same stable
    /// registration identity. It is never reused as a WireGuard key.
    fn store_registration_service_proof_key(
        &self,
        account_id: &str,
        registration_id: &str,
        key: &ConnectServiceProofKey,
    ) -> Result<bool, ApiError> {
        let _ = (account_id, registration_id, key);
        Ok(false)
    }

    /// Reload the Ed25519 service-proof key after restart for an enrollment retry.
    fn load_registration_service_proof_key(
        &self,
        account_id: &str,
        registration_id: &str,
    ) -> Result<Option<ConnectServiceProofKey>, ApiError> {
        let _ = (account_id, registration_id);
        Ok(None)
    }

    /// Load the bound Ed25519 key for future controller-adapter challenge signing.
    fn load_service_proof_key(
        &self,
        account_id: &str,
        device_id: &str,
    ) -> Result<Option<ConnectServiceProofKey>, ApiError> {
        let _ = (account_id, device_id);
        Ok(None)
    }

    /// Reload an unbound key after a process restart so the same
    /// `registration_id` can be retried without generating a new identity.
    fn load_registration_key(
        &self,
        account_id: &str,
        registration_id: &str,
    ) -> Result<Option<WgPrivateKey>, ApiError>;

    /// Return the account's latest pending registration ID after app restart.
    /// The ID is not secret and is stored as a credential-store locator so the
    /// caller can retry enrollment with the same key and idempotency identity.
    fn pending_registration_id(&self, account_id: &str) -> Result<Option<String>, ApiError>;

    /// Bind a stored registration to Connect's server-generated device ID.
    fn bind_registration(
        &self,
        account_id: &str,
        registration_id: &str,
        device_id: &str,
    ) -> Result<(), ApiError>;

    /// Load a previously bound key by its server-generated device ID.
    fn load(&self, account_id: &str, device_id: &str) -> Result<Option<WgPrivateKey>, ApiError>;

    /// Remove the stored key after tunnel teardown and server-side revocation.
    fn remove(&self, account_id: &str, device_id: &str) -> Result<(), ApiError>;

    /// Remove a pending local registration after enrollment definitively fails.
    fn remove_registration(&self, account_id: &str, registration_id: &str) -> Result<(), ApiError>;
}
