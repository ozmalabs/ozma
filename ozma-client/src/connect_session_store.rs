// SPDX-License-Identifier: AGPL-3.0-only
//! Protected persistence for rotating Ozma Connect account sessions.
//!
//! The adapter stores the session in the platform's native credential store.
//! It has no file, environment-variable, or logging fallback. Because refresh
//! tokens are single-use and the native credential store has no transaction
//! spanning a refresh request and this write, callers must serialize refresh operations
//! and immediately persist each successfully rotated session.

use ozma_protocol::ApiError;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::connect::{ConnectSession, ConnectUser};
use crate::error::codes;

const SECRET_SERVICE_NAME: &str = "io.ozmalabs.ozma-connect.session";
const LAST_ACCOUNT_ENTRY: &str = "account:last-used";

/// Account-session storage backed by the platform's native credential service.
/// Linux uses Secret Service; macOS uses Keychain; Windows uses Credential
/// Manager. Unavailable stores produce an error rather than plaintext fallback.
#[derive(Clone, Copy, Debug, Default)]
pub struct SecretServiceConnectSessionStore;

impl SecretServiceConnectSessionStore {
    fn entry(account_id: &str) -> Result<keyring::Entry, ApiError> {
        validate_account_id(account_id)?;
        keyring::Entry::new(SECRET_SERVICE_NAME, &format!("account:{account_id}"))
            .map_err(|_| store_unavailable("open account session"))
    }

    fn last_account_entry() -> Result<keyring::Entry, ApiError> {
        keyring::Entry::new(SECRET_SERVICE_NAME, LAST_ACCOUNT_ENTRY)
            .map_err(|_| store_unavailable("open last-account locator"))
    }

    /// Persist a session bound to the exact normalized Connect API base URL.
    /// Clients should use this variant so credentials cannot be loaded for a
    /// different service origin by changing command-line configuration.
    pub fn save_for_origin(
        &self,
        session: &ConnectSession,
        service_origin: &str,
    ) -> Result<(), ApiError> {
        if service_origin.trim().is_empty() || service_origin.len() > 2048 {
            return Err(store_unavailable("validate Connect service origin"));
        }
        self.save_inner(session, service_origin)
    }

    fn save_inner(&self, session: &ConnectSession, service_origin: &str) -> Result<(), ApiError> {
        let (user, access_token, refresh_token, expires_in) = session.persistence_parts();
        let record = SessionRecord {
            version: 2,
            user,
            access_token: Some(access_token),
            refresh_token: Some(refresh_token),
            expires_in,
            service_origin: Some(service_origin.to_owned()),
            authenticated_at_ms: None,
        };
        let bytes = Zeroizing::new(
            serde_json::to_vec(&record).map_err(|_| store_unavailable("encode account session"))?,
        );
        let entry = Self::entry(&record.user.id)?;
        entry
            .set_secret(bytes.as_slice())
            .map_err(|_| store_unavailable("write account session"))?;
        Self::last_account_entry()?
            .set_secret(record.user.id.as_bytes())
            .map_err(|_| store_unavailable("write last-account locator"))
    }

    /// Load the last session only if it belongs to this Connect service URL.
    pub fn load_last_for_origin(
        &self,
        service_origin: &str,
    ) -> Result<Option<ConnectSession>, ApiError> {
        let entry = Self::last_account_entry()?;
        let account_id = match entry.get_secret() {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(_) => return Err(store_unavailable("read last-account locator")),
        };
        let account_id = std::str::from_utf8(&account_id)
            .map_err(|_| store_unavailable("validate last-account locator"))?;
        validate_account_id(account_id)?;
        self.load_for_origin(account_id, service_origin)
    }

    /// Load only if the stored account session was issued by this exact
    /// normalized Connect API base URL.
    pub fn load_for_origin(
        &self,
        account_id: &str,
        service_origin: &str,
    ) -> Result<Option<ConnectSession>, ApiError> {
        if service_origin.trim().is_empty() || service_origin.len() > 2048 {
            return Err(store_unavailable("validate Connect service origin"));
        }
        self.load_inner(account_id, service_origin)
    }

    fn load_inner(
        &self,
        account_id: &str,
        expected_origin: &str,
    ) -> Result<Option<ConnectSession>, ApiError> {
        let entry = Self::entry(account_id)?;
        let bytes = match entry.get_secret() {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(_) => return Err(store_unavailable("read account session")),
        };
        let mut record: SessionRecord = serde_json::from_slice(&bytes)
            .map_err(|_| store_unavailable("decode account session"))?;
        if !matches!(record.version, 1 | 2) || record.user.id != account_id {
            return Err(store_unavailable("validate account session"));
        }
        if record.service_origin.as_deref() != Some(expected_origin) {
            return Err(store_unavailable(
                "match the account session to this Connect service",
            ));
        }
        match (record.access_token.take(), record.refresh_token.take()) {
            (Some(access_token), Some(refresh_token)) => ConnectSession::from_persistence_parts(
                record.user.clone(),
                access_token,
                refresh_token,
                record.expires_in,
            )
            .map(Some)
            .ok_or_else(|| store_unavailable("validate account session")),
            (access_token, refresh_token) => {
                if let Some(mut access_token) = access_token {
                    access_token.zeroize();
                }
                if let Some(mut refresh_token) = refresh_token {
                    refresh_token.zeroize();
                }
                Err(store_unavailable("read complete account session"))
            }
        }
    }

    /// Remove a saved account session. Missing entries are already removed.
    pub fn delete(&self, account_id: &str) -> Result<(), ApiError> {
        let entry = Self::entry(account_id)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(store_unavailable("delete account session")),
        }?;
        let last = Self::last_account_entry()?;
        let stored_account = match last.get_secret() {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(keyring::Error::NoEntry) => return Ok(()),
            Err(_) => return Err(store_unavailable("read last-account locator")),
        };
        if stored_account.as_slice() == account_id.as_bytes() {
            match last.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => {}
                Err(_) => return Err(store_unavailable("delete last-account locator")),
            }
        }
        Ok(())
    }
}

/// Versioned payload stored as a single credential. It deliberately has no
/// `Debug` implementation and clears token strings when dropped.
#[derive(Serialize, Deserialize)]
struct SessionRecord {
    version: u8,
    user: ConnectUser,
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authenticated_at_ms: Option<u64>,
    #[serde(default)]
    service_origin: Option<String>,
}

impl Drop for SessionRecord {
    fn drop(&mut self) {
        if let Some(token) = &mut self.access_token {
            token.zeroize();
        }
        if let Some(token) = &mut self.refresh_token {
            token.zeroize();
        }
    }
}

fn validate_account_id(account_id: &str) -> Result<(), ApiError> {
    if account_id.is_empty()
        || account_id.len() > 64
        || !account_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(ApiError::new(
            codes::CLIENT_CONNECT_KEY_STORE,
            "Connect session store received an invalid account identifier.",
        ));
    }
    Ok(())
}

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
