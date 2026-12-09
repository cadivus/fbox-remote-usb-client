//! Credential resolution, validation, and non-plaintext persistence.
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::prelude::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::service::{AuthStatus, CredentialSource};
pub struct StoredCredentials {
    user: String,
    password: String,
}

impl StoredCredentials {
    pub fn new(user: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            password: password.into(),
        }
    }

    pub fn from_parts(user: String, password: String) -> Self {
        Self { user, password }
    }

    /// Box user name.
    pub fn user(&self) -> &str {
        &self.user
    }

    /// Clone the user name without touching the password.
    pub fn user_string(&self) -> String {
        self.user.clone()
    }
    pub(crate) fn password(&self) -> &str {
        &self.password
    }

    /// Owner-only redacted summary safe for logs and RPC.
    pub fn redacted(&self) -> String {
        format!("user={} (password hidden)", self.user)
    }
}

#[cfg(test)]
impl std::fmt::Debug for StoredCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StoredCredentials")
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Backend selected via `FBOX_CREDENTIAL_STORE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CredentialStore {
    /// Owner-only file (default).
    #[default]
    File,
    /// OS Secret Service; reserved, not compiled in.
    Keyring,
    /// Runtime only; nothing is persisted.
    None,
}

impl CredentialStore {
    /// Parse `keyring|file|none` (case-insensitive); empty/unknown defaults to `file`.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "file" => Self::File,
            "keyring" => Self::Keyring,
            "none" => Self::None,
            _ => Self::File,
        }
    }
}
pub fn default_credential_path() -> io::Result<PathBuf> {
    let override_path = std::env::var("FBOX_CREDENTIAL_FILE")
        .ok()
        .map(|value| value.trim().to_string());
    if let Some(override_path) = override_path {
        if !override_path.is_empty() {
            return Ok(PathBuf::from(override_path));
        }
    }
    let config_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|value| !value.is_empty());
    let base = match config_home {
        Some(home) => PathBuf::from(home),
        None => {
            let home = std::env::var_os("HOME")
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
            PathBuf::from(home).join(".config")
        }
    };
    Ok(base.join("fbox-usb/credentials"))
}

/// Wire format for the file store.
#[derive(Serialize, Deserialize)]
struct FilePayload {
    user: String,
    password: String,
}

/// Load credentials from `path`, validating ownership/mode **before** trusting
/// the contents. Returns `Ok(None)` when the path is absent (a valid "no login"
/// state); `Err` when the file exists but its permissions make it unsafe
/// (a symlink, group/world readable, or not owned by the effective user).
pub fn load_credentials(path: &Path) -> io::Result<Option<StoredCredentials>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "credential file is a symlink",
        ));
    }
    let mode = metadata.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("credential file is group/world readable (mode {mode:o})"),
        ));
    }
    let euid = unsafe { libc::geteuid() };
    if metadata.uid() != euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "credential file is not owned by the effective user",
        ));
    }
    let payload: FilePayload =
        serde_json::from_str(&fs::read_to_string(path)?).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid credential file: {error}"),
            )
        })?;
    Ok(Some(StoredCredentials::from_parts(
        payload.user,
        payload.password,
    )))
}

/// Atomically write credentials to `path` as owner-only `0600` (temp file +
/// `rename`), creating the parent directory with mode `0700`.
pub fn save_credentials(path: &Path, credentials: &StoredCredentials) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    let payload = FilePayload {
        user: credentials.user_string(),
        password: credentials.password().to_string(),
    };
    let encoded = serde_json::to_string(&payload).map_err(io::Error::other)?;
    let dir = parent
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let temp = dir.join(format!(
        ".credentials.{}.{}.tmp",
        std::process::id(),
        nanos()
    ));
    {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)?;
        use std::io::Write;
        file.write_all(encoded.as_bytes())?;
        file.sync_all()?;
    }
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&temp, path)?;
    // Defensive: re-assert owner-only bits on the destination.
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
pub struct CredentialManager {
    inner: Mutex<Inner>,
}

struct Inner {
    store: CredentialStore,
    path: PathBuf,
    runtime: Option<StoredCredentials>,
    source: CredentialSource,
    env_suppressed: bool,
}

impl CredentialManager {
    /// Resolve store, path, and any startup credentials (file, then env
    /// fallback in `current`). A corrupt or mis-permissioned file is reported,
    /// not fatal, so the daemon can still start for `status`/`login`.
    pub fn from_env() -> Self {
        let store =
            CredentialStore::parse(&std::env::var("FBOX_CREDENTIAL_STORE").unwrap_or_default());
        let path = default_credential_path().unwrap_or_else(|_| PathBuf::from("credentials"));
        let mut inner = Inner {
            store,
            path,
            runtime: None,
            source: CredentialSource::None,
            env_suppressed: false,
        };
        Self::resolve_startup(&mut inner);
        Self {
            inner: Mutex::new(inner),
        }
    }

    /// Build with an explicit store and path (tests / already-resolved callers).
    pub fn new(store: CredentialStore, path: PathBuf) -> Self {
        Self {
            inner: Mutex::new(Inner {
                store,
                path,
                runtime: None,
                source: CredentialSource::None,
                env_suppressed: false,
            }),
        }
    }

    fn resolve_startup(inner: &mut Inner) {
        if inner.store != CredentialStore::File {
            return;
        }
        match load_credentials(&inner.path) {
            Ok(Some(credentials)) => {
                inner.runtime = Some(credentials);
                inner.source = CredentialSource::File;
            }
            Ok(None) => {}
            Err(error) => eprintln!(
                "aura-usbd: ignoring credential file {}: {error}",
                inner.path.display()
            ),
        }
    }

    /// Active credentials and their source, honoring env fallback unless a
    /// `login`/`logout` suppressed it.
    pub fn current(&self) -> Result<ActiveCredentials, CredentialError> {
        let inner = self.inner.lock().expect("credential manager poisoned");
        if let Some(credentials) = &inner.runtime {
            return Ok(ActiveCredentials {
                user: credentials.user_string(),
                password: credentials.password().to_string(),
                source: inner.source,
            });
        }
        if !inner.env_suppressed {
            if let Some((user, password)) = env_credentials() {
                return Ok(ActiveCredentials {
                    user,
                    password,
                    source: CredentialSource::Environment,
                });
            }
        }
        Err(CredentialError(None))
    }

    /// Current login state, never including the password. Never errors: an
    /// "unconfigured" state is reported as `logged_in: false`.
    pub fn state(&self) -> AuthStatus {
        let inner = self.inner.lock().expect("credential manager poisoned");
        let (logged_in, user, source) = if let Some(runtime) = &inner.runtime {
            (true, Some(runtime.user_string()), inner.source)
        } else if !inner.env_suppressed {
            match env_credentials() {
                Some((user, _)) => (true, Some(user), CredentialSource::Environment),
                None => (false, None, CredentialSource::None),
            }
        } else {
            (false, None, CredentialSource::None)
        };
        AuthStatus {
            logged_in,
            user,
            source,
            session_active: false,
        }
    }

    /// Login credentials, optionally persisting to the store. Sets
    /// `env_suppressed` so env credentials cannot reactivate. Returns the source
    /// of the newly active credentials.
    pub fn login(
        &self,
        user: Option<String>,
        password: String,
        save: bool,
    ) -> Result<CredentialSource, CredentialError> {
        let mut inner = self.inner.lock().expect("credential manager poisoned");
        let user = match user {
            Some(user) => user,
            None => inner
                .runtime
                .as_ref()
                .map(|credentials| credentials.user_string())
                .ok_or_else(|| CredentialError(Some("login requires a user name".to_string())))?,
        };
        let credentials = StoredCredentials::new(user, password);
        if save {
            return match inner.store {
                CredentialStore::File => {
                    save_credentials(&inner.path, &credentials)?;
                    inner.runtime = Some(credentials);
                    inner.source = CredentialSource::File;
                    Ok(CredentialSource::File)
                }
                CredentialStore::Keyring => Err(CredentialError(Some(
                    "credential store 'keyring' is not compiled in".to_string(),
                ))),
                CredentialStore::None => {
                    inner.runtime = Some(credentials);
                    inner.source = CredentialSource::Memory;
                    inner.env_suppressed = true;
                    Ok(CredentialSource::Memory)
                }
            };
        }
        inner.runtime = Some(credentials);
        inner.source = CredentialSource::Memory;
        inner.env_suppressed = true;
        Ok(CredentialSource::Memory)
    }
    pub fn logout(&self) -> Result<(), CredentialError> {
        let mut inner = self.inner.lock().expect("credential manager poisoned");
        if inner.store == CredentialStore::File {
            let _ = fs::remove_file(&inner.path);
        }
        inner.runtime = None;
        inner.source = CredentialSource::None;
        inner.env_suppressed = true;
        Ok(())
    }

    /// Backend and configured path (never the contents).
    pub fn store(&self) -> CredentialStore {
        self.inner.lock().expect("poisoned").store
    }

    pub fn path(&self) -> PathBuf {
        self.inner.lock().expect("poisoned").path.clone()
    }
}

/// Resolved active credentials (password is caller-internal only).
#[derive(Clone)]
pub struct ActiveCredentials {
    pub user: String,
    /// Never log or serialize this.
    pub password: String,
    pub source: CredentialSource,
}

impl ActiveCredentials {
    /// Owner-only redacted summary safe for logs and RPC.
    #[allow(dead_code)]
    pub fn redacted(&self) -> String {
        format!("user={} (password hidden)", self.user)
    }
}

/// "No active credentials" error.
#[derive(Debug, Clone)]
pub struct CredentialError(pub Option<String>);

impl std::fmt::Display for CredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(message) => write!(f, "{message}"),
            None => write!(f, "no credentials are configured"),
        }
    }
}

impl std::error::Error for CredentialError {}

impl std::convert::From<std::io::Error> for CredentialError {
    fn from(error: std::io::Error) -> Self {
        CredentialError(Some(error.to_string()))
    }
}

fn env_credentials() -> Option<(String, String)> {
    let user = std::env::var("FBOX_USER")
        .ok()
        .filter(|value| !value.is_empty())?;
    let password = std::env::var("FBOX_PASSWORD")
        .ok()
        .filter(|value| !value.is_empty())?;
    Some((user, password))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("fbox-cred-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn file_round_trip_is_owner_only() {
        let dir = temp_dir("round");
        let path = dir.join("credentials");
        assert!(load_credentials(&path).expect("load").is_none());
        let credentials = StoredCredentials::new("alice", "s3cret");
        save_credentials(&path, &credentials).expect("save");

        let metadata = fs::symlink_metadata(&path).expect("metadata");
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "file must be 0600"
        );

        let loaded = load_credentials(&path).expect("load").expect("present");
        assert_eq!(loaded.user(), "alice");
        assert_eq!(loaded.password(), "s3cret");
        let redacted = loaded.redacted();
        assert!(redacted.contains("password hidden"));
        assert!(!redacted.contains("s3cret"), "redacted must hide password");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn group_readable_file_is_rejected_on_load() {
        let dir = temp_dir("perm");
        let path = dir.join("credentials");
        save_credentials(&path, &StoredCredentials::new("alice", "s3cret")).expect("save");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("chmod");
        let error = load_credentials(&path).expect_err("must reject group-readable");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn manager_file_login_and_logout() {
        let dir = temp_dir("mgr");
        let path = dir.join("credentials");
        fs::create_dir_all(&dir).expect("dir");
        let manager = CredentialManager::new(CredentialStore::File, path.clone());
        assert!(manager.current().is_err(), "no creds at start");
        manager
            .login(Some("bob".into()), "pw123".into(), true)
            .expect("login");
        let active = manager.current().expect("active");
        assert_eq!(active.user, "bob");
        assert_eq!(active.source, CredentialSource::File);
        let persisted = load_credentials(&manager.path())
            .expect("reload")
            .expect("persisted");
        assert_eq!(persisted.user(), "bob");

        manager.logout().expect("logout");
        assert!(manager.current().is_err(), "logout clears runtime");
        assert!(!path.exists(), "logout removes persisted file");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn no_save_login_is_memory_only() {
        let dir = temp_dir("mem");
        let path = dir.join("credentials");
        let manager = CredentialManager::new(CredentialStore::File, path.clone());
        manager
            .login(Some("carol".into()), "pw".into(), false)
            .expect("login no-save");
        assert!(manager.current().is_ok(), "memory login active");
        assert_eq!(
            manager.current().expect("active").source,
            CredentialSource::Memory
        );
        assert!(!path.exists(), "no-save writes nothing");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn logout_blocks_env_fallback() {
        let dir = temp_dir("envblk");
        let manager = CredentialManager::new(CredentialStore::None, dir.join("x"));
        assert!(manager.current().is_err());
        manager
            .login(Some("d".into()), "p".into(), false)
            .expect("login");
        assert!(manager.current().is_ok());
        manager.logout().expect("logout");
        assert!(
            manager.current().is_err(),
            "env fallback suppressed post-logout"
        );
    }

    #[test]
    fn none_store_login_is_memory() {
        let manager = CredentialManager::new(CredentialStore::None, PathBuf::from("/unused"));
        assert_eq!(
            manager
                .login(Some("e".into()), "p".into(), true)
                .expect("login"),
            CredentialSource::Memory,
            "none store cannot persist"
        );
    }

    #[test]
    fn store_parsing_defaults_to_file() {
        assert_eq!(CredentialStore::parse("keyring"), CredentialStore::Keyring);
        assert_eq!(CredentialStore::parse("NONE"), CredentialStore::None);
        assert_eq!(CredentialStore::parse(""), CredentialStore::File);
        assert_eq!(CredentialStore::parse("bogus"), CredentialStore::File);
    }
}
