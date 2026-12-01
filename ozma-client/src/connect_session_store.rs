// SPDX-License-Identifier: AGPL-3.0-only
//! Protected persistence for rotating Ozma Connect account sessions.
//!
//! This Linux adapter stores the session in the desktop Secret Service only.
//! It has no file, environment-variable, or logging fallback. Because refresh
//! tokens are single-use and the Secret Service has no transaction spanning a
//! refresh request and this write, callers must serialize refresh operations
//! and immediately persist each successfully rotated session.

use ozma_protocol::ApiError;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::connect::{ConnectSession, ConnectUser};
use crate::error::codes;

const SECRET_SERVICE_NAME: &str = "io.ozmalabs.ozma-connect.session";

/// Linux account-session storage backed by the unlocked desktop Secret Service.
#[derive(Clone, Copy, Debug, Default)]
pub struct SecretServiceConnectSessionStore;

impl SecretServiceConnectSessionStore {
    fn entry(account_id: &str) -> Result<keyring::Entry, ApiError> {
        validate_account_id(account_id)?;
        keyring::Entry::new(SECRET_SERVICE_NAME, &format!("account:{account_id}"))
            .map_err(|_| store_unavailable("open account session"))
    }

    /// Persist the current access/refresh pair, replacing any previous pair.
    /// The account identifier comes from the authenticated session itself.
    pub fn save(&self, session: &ConnectSession) -> Result<(), ApiError> {
        let (user, access_token, refresh_token, expires_in) = session.persistence_parts();
        let record = SessionRecord {
            version: 1,
            user,
            access_token: Some(access_token),
            refresh_token: Some(refresh_token),
            expires_in,
        };
        let bytes = Zeroizing::new(
            serde_json::to_vec(&record).map_err(|_| store_unavailable("encode account session"))?,
        );
        let entry = Self::entry(&record.user.id)?;
        entry
            .set_secret(bytes.as_slice())
            .map_err(|_| store_unavailable("write account session"))
    }

    /// Load a saved session for one account. A malformed or mismatched record
    /// fails closed and is never returned as another user's session.
    pub fn load(&self, account_id: &str) -> Result<Option<ConnectSession>, ApiError> {
        let entry = Self::entry(account_id)?;
        let bytes = match entry.get_secret() {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(_) => return Err(store_unavailable("read account session")),
        };
        let mut record: SessionRecord = serde_json::from_slice(&bytes)
            .map_err(|_| store_unavailable("decode account session"))?;
        if record.version != 1 || record.user.id != account_id {
            return Err(store_unavailable("validate account session"));
        }
        let access_token = record
            .access_token
            .take()
            .ok_or_else(|| store_unavailable("read account access token"))?;
        let refresh_token = record
            .refresh_token
            .take()
            .ok_or_else(|| store_unavailable("read account refresh token"))?;
        ConnectSession::from_persistence_parts(
            record.user.clone(),
            access_token,
            refresh_token,
            record.expires_in,
        )
        .map(Some)
        .ok_or_else(|| store_unavailable("validate account session"))
    }

    /// Remove a saved account session. Missing entries are already removed.
    pub fn delete(&self, account_id: &str) -> Result<(), ApiError> {
        let entry = Self::entry(account_id)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(store_unavailable("delete account session")),
        }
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
        format!("The Linux Secret Service could not {operation}."),
    )
    .with_remediation(
        "Unlock GNOME Keyring or KWallet and ensure a user D-Bus session is available.",
    )
}
