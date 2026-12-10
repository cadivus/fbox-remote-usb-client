//! Credential resolution, validation, and non-plaintext persistence.
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::prelude::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::service::{AuthStatus, CredentialSource};
pub const DEFAULT_BOX_HOST: &str = "192.168.178.1";

/// Default UPnP control port. Box default is 49000 (49443 for HTTPS).
pub const DEFAULT_UPNP_PORT: u16 = 49000;
pub struct StoredCredentials {
    user: String,
    password: String,
    host: Option<SocketAddr>,
    upnp_port: Option<u16>,
}

impl StoredCredentials {
    pub fn new(user: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            password: password.into(),
            host: None,
            upnp_port: None,
        }
    }

    pub fn from_parts(user: String, password: String) -> Self {
        Self {
            user,
            password,
            host: None,
            upnp_port: None,
        }
    }

    /// Set the box endpoint (non-secret).
    pub fn with_host(mut self, host: Option<SocketAddr>) -> Self {
        self.host = host;
        self
    }

    /// Set the UPnP control port; `None` keeps the 49000 default.
    pub fn with_upnp_port(mut self, upnp_port: Option<u16>) -> Self {
        self.upnp_port = upnp_port;
        self
    }

    /// Box user name.
    pub fn user(&self) -> &str {
        &self.user
    }

    /// Clone the user name without touching the password.
    pub fn user_string(&self) -> String {
        self.user.clone()
    }
    pub fn host(&self) -> Option<SocketAddr> {
        self.host
    }

    /// Stored UPnP control port, or `None` when unset (defaults to 49000).
    pub fn upnp_port(&self) -> Option<u16> {
        self.upnp_port
    }
    pub(crate) fn password(&self) -> &str {
        &self.password
    }

    /// Owner-only summary safe for logs and RPC. Host is non-secret; password
    /// is hidden.
    pub fn redacted(&self) -> String {
        match self.host {
            Some(host) => format!("user={} host={} (password hidden)", self.user, host),
            None => format!("user={} (password hidden)", self.user),
        }
    }
}

#[cfg(test)]
impl std::fmt::Debug for StoredCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StoredCredentials")
            .field("user", &self.user)
            .field("host", &self.host)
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
    let base = xdg_config_home()?;
    Ok(base.join("fbox-usb/credentials"))
}

/// The `$XDG_CONFIG_HOME` base, or `<home>/.config`. A relative `XDG_CONFIG_HOME`
/// is ignored per the XDG base-directory spec; the home falls back to the
/// target-user directory.
fn xdg_config_home() -> io::Result<PathBuf> {
    let override_home = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty());
    match override_home {
        Some(base) => {
            let base = PathBuf::from(base);
            if !base.is_absolute() {
                return home_config_dir();
            }
            Ok(base)
        }
        None => home_config_dir(),
    }
}

fn home_config_dir() -> io::Result<PathBuf> {
    let home = target_home_dir()?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
    Ok(home.join(".config"))
}

/// Authoritative home for the current **effective** user.
///
/// Under `sudo -u <daemon-user>` without `-H`, an inherited `$HOME` may point at
/// the caller. When we run as a real (non-root) user, prefer that user's passwd
/// entry (`pw_dir`) so the store and socket resolve to the daemon user, not the
/// invoking user. Root or unknown users fall back to `$HOME`.
pub fn target_home_dir() -> io::Result<Option<PathBuf>> {
    let euid = unsafe { libc::geteuid() };
    if euid != 0 {
        unsafe {
            let entry = libc::getpwuid(euid);
            if !entry.is_null() {
                let dir = std::ffi::CStr::from_ptr((*entry).pw_dir).to_string_lossy();
                if !dir.is_empty() {
                    return Ok(Some(PathBuf::from(dir.as_ref())));
                }
            }
        }
    }
    Ok(std::env::var_os("HOME").map(PathBuf::from))
}
#[derive(Serialize, Deserialize)]
struct FilePayload {
    user: String,
    password: String,
    #[serde(default)]
    host: Option<SocketAddr>,
    #[serde(default)]
    upnp_port: Option<u16>,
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
    Ok(Some(
        StoredCredentials::from_parts(payload.user, payload.password)
            .with_host(payload.host)
            .with_upnp_port(payload.upnp_port),
    ))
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
        host: credentials.host(),
        upnp_port: credentials.upnp_port(),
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
                host: credentials.host(),
                upnp_port: credentials.upnp_port(),
                source: inner.source,
            });
        }
        if !inner.env_suppressed {
            if let Some((user, password, host)) = env_credentials() {
                return Ok(ActiveCredentials {
                    user,
                    password,
                    host,
                    upnp_port: None,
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
        let (logged_in, user, host, source) = if let Some(runtime) = &inner.runtime {
            (
                true,
                Some(runtime.user_string()),
                runtime.host(),
                inner.source,
            )
        } else if !inner.env_suppressed {
            match env_credentials() {
                Some((user, _, host)) => (true, Some(user), host, CredentialSource::Environment),
                None => (false, None, None, CredentialSource::None),
            }
        } else {
            (false, None, None, CredentialSource::None)
        };
        AuthStatus {
            logged_in,
            user,
            host,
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
        host: Option<SocketAddr>,
        save: bool,
    ) -> Result<CredentialSource, CredentialError> {
        let mut inner = self.inner.lock().expect("credential manager poisoned");
        if password.is_empty() {
            return Err(CredentialError(Some(
                "login requires a password".to_string(),
            )));
        }
        let user = match user {
            Some(user) => user,
            None => inner
                .runtime
                .as_ref()
                .map(|credentials| credentials.user_string())
                .ok_or_else(|| CredentialError(Some("login requires a user name".to_string())))?,
        };
        if user.trim().is_empty() {
            return Err(CredentialError(Some(
                "login requires a user name".to_string(),
            )));
        }
        let previous_host = inner.runtime.as_ref().and_then(|c| c.host());
        let host = host.or(previous_host).or_else(default_box_address);
        let credentials = StoredCredentials::new(user, password).with_host(host);
        if save {
            return match inner.store {
                CredentialStore::File => {
                    save_credentials(&inner.path, &credentials)?;
                    inner.runtime = Some(credentials);
                    inner.source = CredentialSource::File;
                    inner.env_suppressed = true;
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
        // Logout always removes the configured persisted path. This also clears
        // a file left by an earlier `file` backend when current backend is
        // `none` or `keyring`.
        let removal_error = match fs::remove_file(&inner.path) {
            Ok(()) => None,
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => Some(error),
        };
        inner.runtime = None;
        inner.source = CredentialSource::None;
        inner.env_suppressed = true;
        if let Some(error) = removal_error {
            return Err(CredentialError(Some(format!(
                "remove credential file {}: {error}",
                inner.path.display()
            ))));
        }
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
    pub host: Option<SocketAddr>,
    /// UPnP control port override; `None` uses the 49000 default.
    pub upnp_port: Option<u16>,
    pub source: CredentialSource,
}

impl ActiveCredentials {
    /// Owner-only redacted summary safe for logs and RPC. Host is non-secret.
    #[allow(dead_code)]
    pub fn redacted(&self) -> String {
        match self.host {
            Some(host) => format!("user={} host={} (password hidden)", self.user, host),
            None => format!("user={} (password hidden)", self.user),
        }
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

fn env_credentials() -> Option<(String, String, Option<SocketAddr>)> {
    let user = std::env::var("FBOX_USER")
        .ok()
        .filter(|value| !value.is_empty())?;
    let password = std::env::var("FBOX_PASSWORD")
        .ok()
        .filter(|value| !value.is_empty())?;
    let host = env_box_address();
    Some((user, password, host))
}

/// `FBOX_HOST` parsed to a `SocketAddr` (applying `FBOX_UPNP_PORT` when the
/// value omits a port). `None` when unset or unparseable.
fn env_box_address() -> Option<SocketAddr> {
    let raw = std::env::var("FBOX_HOST")
        .ok()
        .filter(|value| !value.trim().is_empty())?;
    let raw = raw.trim();
    if raw.contains(':') {
        return raw.parse().ok();
    }
    let port = std::env::var("FBOX_UPNP_PORT")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(DEFAULT_UPNP_PORT);
    format!("{raw}:{port}").parse().ok()
}
pub fn default_box_address() -> Option<SocketAddr> {
    format!("{DEFAULT_BOX_HOST}:{DEFAULT_UPNP_PORT}")
        .parse()
        .ok()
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
    fn file_store_persists_host_and_upnp_port() {
        let dir = temp_dir("host");
        let path = dir.join("credentials");
        let host: SocketAddr = "192.168.30.5:49200".parse().expect("host");
        let credentials = StoredCredentials::new("alice", "s3cret")
            .with_host(Some(host))
            .with_upnp_port(Some(49200));
        save_credentials(&path, &credentials).expect("save");

        let loaded = load_credentials(&path).expect("reload").expect("present");
        assert_eq!(
            loaded.host(),
            Some(host),
            "host round-trips through the store"
        );
        assert_eq!(
            loaded.upnp_port(),
            Some(49200),
            "upnp_port round-trips through the store"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn file_store_without_host_loads_as_default() {
        let dir = temp_dir("nohost");
        let path = dir.join("credentials");
        let legacy = serde_json::json!({ "user": "alice", "password": "s3cret" });
        fs::write(&path, serde_json::to_string(&legacy).expect("encode")).expect("write");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");

        let loaded = load_credentials(&path).expect("load").expect("present");
        assert_eq!(loaded.user(), "alice");
        assert_eq!(loaded.host(), None, "an absent host is not a load error");
        assert_eq!(loaded.upnp_port(), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn login_reuses_stored_host_when_not_supplied() {
        let dir = temp_dir("rehost");
        let path = dir.join("credentials");
        fs::create_dir_all(&dir).expect("dir");
        let manager = CredentialManager::new(CredentialStore::File, path.clone());
        let host: SocketAddr = "192.168.30.5:49000".parse().expect("host");
        manager
            .login(Some("bob".into()), "pw1".into(), Some(host), true)
            .expect("first login");
        assert_eq!(manager.current().expect("active").host, Some(host));
        // A later login that omits the host keeps the stored one.
        manager
            .login(Some("bob".into()), "pw2".into(), None, true)
            .expect("second login");
        assert_eq!(
            manager.current().expect("active").host,
            Some(host),
            "an omitted host must fall back to the stored value"
        );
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
            .login(Some("bob".into()), "pw123".into(), None, true)
            .expect("login");
        let active = manager.current().expect("active");
        assert_eq!(active.user, "bob");
        assert_eq!(active.source, CredentialSource::File);
        assert!(
            manager.inner.lock().expect("manager").env_suppressed,
            "file login must suppress environment fallback"
        );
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
    fn empty_login_values_are_rejected() {
        let dir = temp_dir("empty-login");
        let manager = CredentialManager::new(CredentialStore::None, dir.join("credentials"));
        assert!(manager
            .login(Some("alice".into()), String::new(), None, false)
            .is_err());
        assert!(manager
            .login(Some(" ".into()), "pw".into(), None, false)
            .is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn no_save_login_is_memory_only() {
        let dir = temp_dir("mem");
        let path = dir.join("credentials");
        let manager = CredentialManager::new(CredentialStore::File, path.clone());
        manager
            .login(Some("carol".into()), "pw".into(), None, false)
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
            .login(Some("d".into()), "p".into(), None, false)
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
                .login(Some("e".into()), "p".into(), None, true)
                .expect("login"),
            CredentialSource::Memory,
            "none store cannot persist"
        );
    }

    #[test]
    fn logout_removes_stale_file_even_with_none_store() {
        let dir = temp_dir("none-logout");
        let path = dir.join("credentials");
        save_credentials(&path, &StoredCredentials::new("old", "pw")).expect("save");
        let manager = CredentialManager::new(CredentialStore::None, path.clone());
        manager.logout().expect("logout");
        assert!(!path.exists(), "logout removes persisted file");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn store_parsing_defaults_to_file() {
        assert_eq!(CredentialStore::parse("keyring"), CredentialStore::Keyring);
        assert_eq!(CredentialStore::parse("NONE"), CredentialStore::None);
        assert_eq!(CredentialStore::parse(""), CredentialStore::File);
        assert_eq!(CredentialStore::parse("bogus"), CredentialStore::File);
    }
}
