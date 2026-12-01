// SPDX-License-Identifier: AGPL-3.0-only
//! Protected storage boundary for Connect client WireGuard identities.
//!
//! Implementations must use an OS credential store. They must never fall back
//! to config files, environment variables, shell arguments, or logs. The alpha
//! Linux adapter uses the Secret Service and fails closed when the service or
//! unlocked collection is unavailable. It does not use kernel keyutils or the
//! keyring crate's mock store.

use ozma_mesh::WgPrivateKey;
use ozma_protocol::ApiError;
#[cfg(target_os = "linux")]
use serde::{Deserialize, Serialize};
#[cfg(target_os = "linux")]
use zeroize::{Zeroize, Zeroizing};

#[cfg(target_os = "linux")]
use crate::error::codes;

const SECRET_SERVICE_NAME: &str = "io.ozmalabs.ozma-connect.wireguard";

/// Linux client key storage backed only by the desktop Secret Service.
///
/// This requires an accessible, unlocked Secret Service implementation such as
/// GNOME Keyring or KWallet. Calls are synchronous and should be made from a
/// blocking worker when called by an async application.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Default)]
pub struct SecretServiceConnectDeviceKeyStore;

#[cfg(target_os = "linux")]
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
}

/// Versioned secret payload held inside the operating system credential store.
/// It intentionally does not implement `Debug` because `private_key` is secret.
#[cfg(target_os = "linux")]
#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct KeyRecord {
    version: u8,
    registration_id: String,
    private_key: String,
}

#[cfg(target_os = "linux")]
impl Drop for KeyRecord {
    fn drop(&mut self) {
        self.private_key.zeroize();
    }
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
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
        Self::delete(&entry, "remove device key")
    }

    fn remove_registration(&self, account_id: &str, registration_id: &str) -> Result<(), ApiError> {
        let entry = Self::registration_entry(account_id, registration_id)?;
        Self::delete(&entry, "remove pending device key")?;
        self.clear_pending_registration(account_id, registration_id)
    }
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
fn store_unavailable(operation: &'static str) -> ApiError {
    ApiError::new(
        codes::CLIENT_CONNECT_KEY_STORE,
        format!("The Linux Secret Service could not {operation}."),
    )
    .with_remediation(
        "Unlock GNOME Keyring or KWallet and ensure a user D-Bus session is available.",
    )
}

#[cfg(target_os = "linux")]
fn store_conflict() -> ApiError {
    ApiError::new(
        codes::CLIENT_CONNECT_KEY_STORE,
        "The local Connect device identity conflicts with an existing key-store entry.",
    )
}

/// Stores one Connect WireGuard private key before and after device enrollment.
///
/// The caller creates a stable registration ID before calling Connect, then
/// persists the new key with [`Self::store_registration_key`]. After Connect
/// returns its server-generated device ID, the caller binds the registration
/// ID to that ID. Implementations must make `bind_registration` retry-safe and
/// idempotent for the same pair; conflicting bindings must fail closed. A
/// Secret Service store has no cross-entry transaction, so a crash can leave
/// both the pending and bound credential until cleanup retries.
///
/// Account IDs are included so one account cannot select another account's
/// identity. Implementations must validate identifiers before using them as
/// credential-store attributes. Enrollment must not begin unless
/// `store_registration_key` has succeeded.
pub trait ConnectDeviceKeyStore: Send + Sync {
    /// Persist a generated key using a caller-generated stable registration ID.
    fn store_registration_key(
        &self,
        account_id: &str,
        registration_id: &str,
        key: &WgPrivateKey,
    ) -> Result<(), ApiError>;

    /// Reload an unbound key after a process restart so the same
    /// `registration_id` can be retried without generating a new identity.
    fn load_registration_key(
        &self,
        account_id: &str,
        registration_id: &str,
    ) -> Result<Option<WgPrivateKey>, ApiError>;

    /// Return the account's latest pending registration ID after app restart.
    /// The ID is not secret and is stored as a Secret Service locator so the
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
