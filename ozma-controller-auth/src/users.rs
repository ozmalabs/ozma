// SPDX-License-Identifier: AGPL-3.0-only
//! The user store: `users.json`, shared with `controller/users.py`.
//!
//! File format (`UserManager`), written as `json.dumps(data, indent=2)`:
//!
//! ```json
//! {"users": [{"id", "username", "display_name", "email", "connect_account_id",
//!             "role", "created_at", "last_seen", "password_hash"}, ...],
//!  "zone": {"id", "owner_user_id", "name", "subdomain"}}
//! ```
//!
//! Loading follows `User.from_dict`: missing fields take Python's defaults
//! (`role` defaults to `owner`, `display_name` to the username), entries
//! without `id` or `username` are skipped, unknown fields are dropped on the
//! next save. Every write takes the same `flock` on `users.json.lock` that
//! the Python manager takes, re-reads the file if another process replaced
//! it, and replaces it atomically through `users.tmp` (mode 0600). Reads
//! pick up a file another process replaced, so the store and a Python
//! `UserManager` never disagree for longer than one operation.

use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Number, Value};

use crate::password;
use crate::pyjson::{indent2, J};
use crate::scopes::Role;

/// One user, as `users.User`.
#[derive(Debug, Clone, PartialEq)]
pub struct User {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub email: String,
    pub connect_account_id: String,
    pub role: String,
    pub password_hash: String,
    pub created_at: Number,
    pub last_seen: Number,
}

fn num(v: Option<&Value>) -> Number {
    v.and_then(|v| v.as_number().cloned())
        .unwrap_or_else(|| Number::from_f64(0.0).expect("finite"))
}

fn text(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::to_string)
}

fn now_number() -> Number {
    Number::from_f64(crate::jwt::now_secs()).expect("finite clock")
}

fn number_j(n: &Number) -> J {
    match (n.as_i64(), n.as_u64()) {
        (Some(i), _) => J::Int(i as i128),
        (_, Some(u)) => J::Int(u as i128),
        _ => J::Float(n.as_f64().unwrap_or(0.0)),
    }
}

impl User {
    /// `User.from_dict`, or `None` for an entry it would skip.
    pub fn from_value(d: &Value) -> Option<User> {
        let d = d.as_object()?;
        let id = text(d.get("id")).unwrap_or_default();
        let username = text(d.get("username")).unwrap_or_default();
        if id.is_empty() || username.is_empty() {
            return None;
        }
        let display_name = text(d.get("display_name")).filter(|s| !s.is_empty()).unwrap_or_else(|| username.clone());
        Some(User {
            id,
            display_name,
            email: text(d.get("email")).unwrap_or_default(),
            connect_account_id: text(d.get("connect_account_id")).unwrap_or_default(),
            role: text(d.get("role")).unwrap_or_else(|| "owner".into()),
            password_hash: text(d.get("password_hash")).unwrap_or_default(),
            created_at: num(d.get("created_at")),
            last_seen: num(d.get("last_seen")),
            username,
        })
    }

    pub fn role(&self) -> Role {
        Role::parse(&self.role)
    }

    fn public_members(&self) -> Vec<(String, J)> {
        vec![
            ("id".into(), J::str(&self.id)),
            ("username".into(), J::str(&self.username)),
            ("display_name".into(), J::str(&self.display_name)),
            ("email".into(), J::str(&self.email)),
            ("connect_account_id".into(), J::str(&self.connect_account_id)),
            ("role".into(), J::str(&self.role)),
            ("created_at".into(), number_j(&self.created_at)),
            ("last_seen".into(), number_j(&self.last_seen)),
        ]
    }

    /// `User.to_dict()` in its key order, for responses.
    pub fn to_j(&self) -> J {
        J::Obj(self.public_members())
    }

    /// `AuthUserResponse` (pydantic): the same, with the times as floats.
    pub fn to_j_model(&self) -> J {
        let float = |n: &Number| J::Float(n.as_f64().unwrap_or(0.0));
        let mut m = self.public_members();
        for (k, v) in m.iter_mut() {
            if k == "created_at" {
                *v = float(&self.created_at);
            } else if k == "last_seen" {
                *v = float(&self.last_seen);
            }
        }
        J::Obj(m)
    }

    /// `User.to_dict()`: the public profile, never the password hash.
    pub fn to_json(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("id".into(), Value::String(self.id.clone()));
        m.insert("username".into(), Value::String(self.username.clone()));
        m.insert("display_name".into(), Value::String(self.display_name.clone()));
        m.insert("email".into(), Value::String(self.email.clone()));
        m.insert("connect_account_id".into(), Value::String(self.connect_account_id.clone()));
        m.insert("role".into(), Value::String(self.role.clone()));
        m.insert("created_at".into(), Value::Number(self.created_at.clone()));
        m.insert("last_seen".into(), Value::Number(self.last_seen.clone()));
        Value::Object(m)
    }

    fn storage(&self) -> J {
        let mut m = self.public_members();
        m.push(("password_hash".into(), J::str(&self.password_hash)));
        J::Obj(m)
    }
}

/// Fields `update_user` accepts.
#[derive(Debug, Clone, Default)]
pub struct UserUpdate {
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub role: Option<String>,
    /// Ignored when empty, as in Python.
    pub password: Option<String>,
    pub connect_account_id: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("Username already taken: {0}")]
    UsernameTaken(String),
    #[error("Could not acquire lock within timeout")]
    LockTimeout,
    #[error("users file: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Default)]
struct Loaded {
    users: Vec<User>,
    /// `zone`, kept verbatim (owned by Connect sync).
    zone: Option<Value>,
    /// (device, inode, size, mtime ns) of the file this was read from.
    stamp: Option<(u64, u64, u64, i128)>,
}

/// The user store.
#[derive(Debug)]
pub struct UserStore {
    path: PathBuf,
    lock_path: PathBuf,
    state: Mutex<Loaded>,
}

fn stamp(path: &Path) -> Option<(u64, u64, u64, i128)> {
    let md = std::fs::metadata(path).ok()?;
    Some((md.dev(), md.ino(), md.size(), md.mtime() as i128 * 1_000_000_000 + md.mtime_nsec() as i128))
}

struct FileLock(std::fs::File);

impl Drop for FileLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: flock on an open descriptor we own.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl UserStore {
    /// Open `users.json` (missing is an empty store).
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let lock_path = path.with_extension("json.lock");
        let store = Self {
            path,
            lock_path,
            state: Mutex::new(Loaded::default()),
        };
        store.refresh(&mut store.state.lock().unwrap());
        store
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read_file(&self) -> Loaded {
        let st = stamp(&self.path);
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return Loaded {
                stamp: st,
                ..Default::default()
            };
        };
        let Ok(data) = serde_json::from_str::<Value>(&text) else {
            tracing::warn!(path = %self.path.display(), "failed to load users");
            return Loaded {
                stamp: st,
                ..Default::default()
            };
        };
        let mut users: Vec<User> = Vec::new();
        for u in data.get("users").and_then(Value::as_array).into_iter().flatten() {
            match User::from_value(u) {
                // users.py keys by id: a later duplicate replaces the earlier one in place.
                Some(u) => match users.iter_mut().find(|x| x.id == u.id) {
                    Some(existing) => *existing = u,
                    None => users.push(u),
                },
                None => tracing::warn!("skipping invalid user entry: missing id or username"),
            }
        }
        let zone = data.get("zone").filter(|z| z.as_object().is_some_and(|o| !o.is_empty())).cloned();
        Loaded { users, zone, stamp: st }
    }

    fn refresh(&self, state: &mut Loaded) {
        let now = stamp(&self.path);
        if state.stamp != now || now.is_none() {
            *state = self.read_file();
        }
    }

    fn lock(&self) -> Result<FileLock, StoreError> {
        use std::os::fd::AsRawFd;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&self.lock_path)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            // SAFETY: flock on an open descriptor we own.
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(FileLock(f));
            }
            if Instant::now() >= deadline {
                return Err(StoreError::LockTimeout);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn save(&self, state: &mut Loaded) -> Result<(), StoreError> {
        let mut members = vec![("users".to_string(), J::Arr(state.users.iter().map(User::storage).collect()))];
        if let Some(zone) = &state.zone {
            members.push(("zone".into(), zone_j(zone)));
        }
        let text = indent2(&J::Obj(members)).map_err(|e| std::io::Error::other(e.to_string()))?;
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, text.as_bytes())?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, &self.path)?;
        state.stamp = stamp(&self.path);
        Ok(())
    }

    /// Run `f` on fresh state under the file lock, then save if it says so.
    fn write<T>(&self, f: impl FnOnce(&mut Loaded) -> Result<(T, bool), StoreError>) -> Result<T, StoreError> {
        let mut state = self.state.lock().unwrap();
        let _lock = self.lock()?;
        self.refresh(&mut state);
        let (out, changed) = f(&mut state)?;
        if changed {
            self.save(&mut state)?;
        }
        Ok(out)
    }

    fn read<T>(&self, f: impl FnOnce(&Loaded) -> T) -> T {
        let mut state = self.state.lock().unwrap();
        self.refresh(&mut state);
        f(&state)
    }

    pub fn get(&self, id: &str) -> Option<User> {
        self.read(|s| s.users.iter().find(|u| u.id == id).cloned())
    }

    pub fn find_by_username(&self, username: &str) -> Option<User> {
        self.read(|s| s.users.iter().find(|u| u.username == username).cloned())
    }

    pub fn list(&self) -> Vec<User> {
        self.read(|s| s.users.clone())
    }

    pub fn has_users(&self) -> bool {
        self.read(|s| !s.users.is_empty())
    }

    fn new_user(username: &str, display_name: &str, password_hash: String, email: &str, role: &str) -> User {
        User {
            id: uuid::Uuid::new_v4().to_string(),
            username: username.into(),
            display_name: display_name.into(),
            email: email.into(),
            connect_account_id: String::new(),
            role: role.into(),
            password_hash,
            created_at: now_number(),
            last_seen: now_number(),
        }
    }

    /// `create_user`. The password is hashed before the lock is taken.
    pub fn create_user(&self, username: &str, display_name: &str, password: &str, email: &str, role: &str) -> Result<User, StoreError> {
        let hash = if password.is_empty() {
            String::new()
        } else {
            password::hash_password(password)
        };
        self.insert(Self::new_user(username, display_name, hash, email, role))
    }

    /// `create_user_with_hash` (first-run migration of the admin password).
    pub fn create_user_with_hash(&self, username: &str, display_name: &str, password_hash: &str, role: &str) -> Result<User, StoreError> {
        self.insert(Self::new_user(username, display_name, password_hash.into(), "", role))
    }

    fn insert(&self, user: User) -> Result<User, StoreError> {
        self.write(|s| {
            if s.users.iter().any(|u| u.username == user.username) {
                return Err(StoreError::UsernameTaken(user.username.clone()));
            }
            s.users.push(user.clone());
            Ok((user, true))
        })
    }

    /// `update_user`; `Ok(None)` for an unknown user.
    pub fn update_user(&self, id: &str, update: UserUpdate) -> Result<Option<User>, StoreError> {
        let hash = update.password.as_deref().filter(|p| !p.is_empty()).map(password::hash_password);
        self.write(|s| {
            let Some(u) = s.users.iter_mut().find(|u| u.id == id) else {
                return Ok((None, false));
            };
            if let Some(v) = update.display_name {
                u.display_name = v;
            }
            if let Some(v) = update.email {
                u.email = v;
            }
            if let Some(v) = update.role {
                u.role = v;
            }
            if let Some(h) = hash {
                u.password_hash = h;
            }
            if let Some(v) = update.connect_account_id {
                u.connect_account_id = v;
            }
            Ok((Some(u.clone()), true))
        })
    }

    /// `delete_user`.
    pub fn delete_user(&self, id: &str) -> Result<bool, StoreError> {
        self.write(|s| {
            let before = s.users.len();
            s.users.retain(|u| u.id != id);
            let removed = s.users.len() != before;
            Ok((removed, removed))
        })
    }

    /// `authenticate`: verify and record `last_seen`. Blocking (Argon2id,
    /// 64 MiB); call it off the async runtime.
    pub fn authenticate(&self, username: &str, password: &str) -> Result<Option<User>, StoreError> {
        self.write(|s| {
            let Some(u) = s.users.iter_mut().find(|u| u.username == username) else {
                return Ok((None, false));
            };
            if u.password_hash.is_empty() || !password::verify_password(password, &u.password_hash) {
                return Ok((None, false));
            }
            u.last_seen = now_number();
            Ok((Some(u.clone()), true))
        })
    }
}

fn zone_j(zone: &Value) -> J {
    // Zone.to_dict order; other keys are dropped, as Python drops them.
    let s = |k: &str| J::str(zone.get(k).and_then(Value::as_str).unwrap_or_default());
    J::Obj(vec![
        ("id".into(), s("id")),
        ("owner_user_id".into(), s("owner_user_id")),
        ("name".into(), s("name")),
        ("subdomain".into(), s("subdomain")),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_copy() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("users.json");
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python/users.json"),
            &p,
        )
        .unwrap();
        (dir, p)
    }

    #[test]
    fn reads_python_file_and_rewrites_it_byte_identically() {
        let (_d, p) = fixture_copy();
        let original = std::fs::read_to_string(&p).unwrap();
        let store = UserStore::open(&p);
        let users = store.list();
        assert_eq!(users.iter().map(|u| u.username.as_str()).collect::<Vec<_>>(), ["olga", "milo", "gina"]);
        assert_eq!(users[0].display_name, "Olga Ø");
        assert_eq!(users[2].display_name, "gina");
        // A no-op update rewrites the file; the bytes equal Python's output.
        store.update_user(&users[1].id, UserUpdate::default()).unwrap();
        let mut state = store.state.lock().unwrap();
        state.stamp = None;
        drop(state);
        // Python's from_dict turns an empty display_name into the username,
        // so its next save writes the same.
        let expected = original.replace("\"display_name\": \"\"", "\"display_name\": \"gina\"");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), expected);
        assert_eq!(std::fs::metadata(&p).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn python_password_hashes_authenticate() {
        let (_d, p) = fixture_copy();
        let store = UserStore::open(&p);
        let before = store.find_by_username("milo").unwrap().last_seen;
        assert!(store.authenticate("milo", "wrong").unwrap().is_none());
        let u = store.authenticate("milo", "member-pass-1").unwrap().unwrap();
        assert_ne!(u.last_seen, before);
        assert!(store.authenticate("nobody", "x").unwrap().is_none());
    }

    #[test]
    fn crud_and_external_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("users.json");
        let store = UserStore::open(&p);
        assert!(!store.has_users());
        let u = store.create_user("dora", "Dora", "pw-1", "", "member").unwrap();
        assert!(matches!(store.create_user("dora", "", "", "", "guest"), Err(StoreError::UsernameTaken(_))));
        let updated = store
            .update_user(&u.id, UserUpdate { display_name: Some("D".into()), role: Some("guest".into()), ..Default::default() })
            .unwrap()
            .unwrap();
        assert_eq!((updated.display_name.as_str(), updated.role.as_str()), ("D", "guest"));
        assert!(store.update_user("nope", UserUpdate::default()).unwrap().is_none());
        // Another process (the Python manager) replaces the file.
        let other = UserStore::open(&p);
        assert!(other.delete_user(&u.id).unwrap());
        assert!(store.get(&u.id).is_none());
        assert!(!store.delete_user(&u.id).unwrap());
    }
}
