//! Live service: drive device attachment against the box and vhci_hcd.
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use aura_core::recovery::{ATTEMPT_BACKOFF_SECS, MAX_TOGGLES};
use aura_proto::fbox_restart::{AuraRestartClient, AuraRestartError};
use aura_proto::upnp_client::AuraUpnpClient;
use host_export::{
    Attachment, Device, DeviceAttacher, DirectVhciAttacher, PrivHelperAttacher, UsbSpeed,
};
use usbip::server::UrbBackend;
use usbip::wire::{oc, OpCommon, UsbDevice};
use usbip::{AuraBackend, AuraBackendConfig, UsbIpServer};

use crate::credentials::{default_box_address, CredentialManager};
use crate::service::{
    AuthStatus, DaemonStatus, DeviceInfo, DeviceService, DeviceState, LoginRequest, ServiceError,
};

/// How daemon writes vhci sysfs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachMode {
    /// Owner-only privileged helper (portable fallback).
    Helper,
    /// Direct udev-authorized sysfs write (systemd desktop path).
    Direct,
}
pub struct LiveConfig {
    pub box_address: Option<SocketAddr>,
    pub upnp_port: u16,
    pub device_index: usize,
    pub busid: String,
    pub busnum: u32,
    pub devnum: u32,
    pub speed: UsbSpeed,
    pub attach_mode: AttachMode,
}

impl LiveConfig {
    pub fn from_env() -> Result<Self, ServiceError> {
        let port = env_parse("FBOX_UPNP_PORT", 49000)?;
        let address = match std::env::var("FBOX_HOST") {
            Ok(host) => Some(
                (host.as_str(), port)
                    .to_socket_addrs()
                    .map_err(|error| ServiceError::Invalid(format!("resolve FBOX_HOST: {error}")))?
                    .next()
                    .ok_or_else(|| {
                        ServiceError::Invalid("FBOX_HOST resolved to no address".to_string())
                    })?,
            ),
            Err(_) => None,
        };
        let device_index = env_parse("FBOX_DEVICE_INDEX", 0usize)?;
        let busid = std::env::var("FBOX_BUSID").unwrap_or_else(|_| "1-1".to_string());
        let speed = match std::env::var("FBOX_USB_SPEED")
            .unwrap_or_else(|_| "high".to_string())
            .as_str()
        {
            "low" => UsbSpeed::Low,
            "full" => UsbSpeed::Full,
            "high" => UsbSpeed::High,
            "wireless" => UsbSpeed::Wireless,
            "super" => UsbSpeed::Super,
            "super_plus" => UsbSpeed::SuperPlus,
            value => {
                return Err(ServiceError::Invalid(format!(
                    "invalid FBOX_USB_SPEED {value:?}"
                )))
            }
        };
        let attach_mode = match std::env::var("FBOX_ATTACH_MODE")
            .unwrap_or_else(|_| "helper".to_string())
            .as_str()
        {
            "helper" => AttachMode::Helper,
            "direct" => AttachMode::Direct,
            value => {
                return Err(ServiceError::Invalid(format!(
                    "invalid FBOX_ATTACH_MODE {value:?}"
                )))
            }
        };
        Ok(Self {
            box_address: address,
            upnp_port: port,
            device_index,
            busid,
            busnum: env_parse("FBOX_BUSNUM", 1u32)?,
            devnum: env_parse("FBOX_DEVNUM", 2u32)?,
            speed,
            attach_mode,
        })
    }
}

fn env_parse<T>(name: &str, default: T) -> Result<T, ServiceError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match std::env::var(name) {
        Ok(value) => value
            .parse()
            .map_err(|error| ServiceError::Invalid(format!("invalid {name}: {error}"))),
        Err(_) => Ok(default),
    }
}

/// Live device service.
pub struct LiveService {
    config: LiveConfig,
    manager: Arc<CredentialManager>,
    devices: Mutex<BTreeMap<usize, LiveDevice>>,
    helper_process: Mutex<Option<Child>>,
    lifecycle_lock: Mutex<()>,
    self_ref: OnceLock<Weak<LiveService>>,
}

struct LiveDevice {
    backend: Option<Arc<AuraBackend>>,
    attachment: Option<Attachment>,
    info: DeviceInfo,
    server_threads: Vec<JoinHandle<()>>,
}

impl LiveService {
    pub fn new(config: LiveConfig) -> Self {
        Self::with_manager(config, Arc::new(CredentialManager::from_env()))
    }

    fn with_manager(config: LiveConfig, manager: Arc<CredentialManager>) -> Self {
        Self {
            config,
            manager,
            devices: Mutex::new(BTreeMap::new()),
            helper_process: Mutex::new(None),
            lifecycle_lock: Mutex::new(()),
            self_ref: OnceLock::new(),
        }
    }
    pub fn set_self_ref(&self, weak: Weak<LiveService>) {
        let _ = self.self_ref.set(weak);
    }

    /// Resolve active box credentials from the credential manager.
    fn credentials(&self) -> Result<(String, String), ServiceError> {
        let active = self
            .manager
            .current()
            .map_err(|error| ServiceError::Unavailable(error.to_string()))?;
        Ok((active.user, active.password))
    }
    fn session_active(&self) -> bool {
        let devices = self
            .devices
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        devices.values().any(|device| device.backend.is_some())
    }

    /// Current login state plus whether a session is currently held.
    fn current_auth(&self) -> Result<AuthStatus, ServiceError> {
        let mut auth = self.manager.state();
        auth.session_active = self.session_active();
        Ok(auth)
    }

    fn login_with(
        &self,
        request: LoginRequest,
        verify: impl FnOnce(&str, &str, SocketAddr) -> Result<(), ServiceError>,
    ) -> Result<AuthStatus, ServiceError> {
        let LoginRequest {
            user,
            password,
            host,
            save,
        } = request;
        if password.is_empty() {
            return Err(ServiceError::Invalid(
                "login requires a password".to_string(),
            ));
        }
        let previous = self.manager.current().ok();
        let user = user
            .or_else(|| {
                previous
                    .as_ref()
                    .map(|credentials| credentials.user.clone())
            })
            .ok_or_else(|| ServiceError::Invalid("login requires a user name".to_string()))?;
        if user.trim().is_empty() {
            return Err(ServiceError::Invalid(
                "login requires a user name".to_string(),
            ));
        }
        let host = host
            .or_else(|| previous.as_ref().and_then(|credentials| credentials.host))
            .or(self.config.box_address)
            .or_else(default_box_address)
            .expect("built-in FRITZ!Box default host is valid");

        verify(&user, &password, host)?;
        self.manager
            .login(Some(user), password, Some(host), save)
            .map_err(|error| ServiceError::Unavailable(error.to_string()))?;
        self.current_auth()
    }

    fn attacher(&self) -> Result<Box<dyn DeviceAttacher>, ServiceError> {
        match self.config.attach_mode {
            AttachMode::Helper => {
                self.ensure_helper()?;
                Ok(Box::new(PrivHelperAttacher::new().map_err(|error| {
                    ServiceError::Unavailable(error.to_string())
                })?))
            }
            AttachMode::Direct => Ok(Box::new(DirectVhciAttacher::new(0))),
        }
    }

    fn acquire_lifecycle(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lifecycle_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn ensure_helper(&self) -> Result<(), ServiceError> {
        let socket_path = host_export::attach::helper_socket_path()
            .map_err(|error| ServiceError::Unavailable(error.to_string()))?;
        if UnixStream::connect(&socket_path).is_ok() {
            return Ok(());
        }
        let mut command = helper_command(&PathBuf::from(DEFAULT_PRIV_HELPER_PATH), &socket_path);
        command.stdout(Stdio::null()).stderr(Stdio::inherit());
        let mut child = command.spawn().map_err(|error| {
            ServiceError::Unavailable(format!("start privileged helper: {error}"))
        })?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if UnixStream::connect(&socket_path).is_ok() {
                *self
                    .helper_process
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(child);
                return Ok(());
            }
            if let Ok(Some(status)) = child.try_wait() {
                return Err(ServiceError::Unavailable(format!(
                    "privileged helper exited before ready: {status}"
                )));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        Err(ServiceError::Unavailable(
            "privileged helper did not create owner socket".to_string(),
        ))
    }
    fn require_box_address(&self) -> SocketAddr {
        if let Ok(active) = self.manager.current() {
            if let Some(host) = active.host {
                return host;
            }
        }
        if let Some(address) = self.config.box_address {
            return address;
        }
        default_box_address().expect("built-in FRITZ!Box default host is valid")
    }

    /// Effective UPnP control port: a stored override, else the configured
    /// (`FBOX_UPNP_PORT` or 49000) value.
    fn effective_upnp_port(&self) -> u16 {
        self.manager
            .current()
            .ok()
            .and_then(|active| active.upnp_port)
            .unwrap_or(self.config.upnp_port)
    }

    fn open_backend(&self) -> Result<Arc<AuraBackend>, ServiceError> {
        let box_address = self.require_box_address();
        let (user, password) = self.credentials()?;
        let mut backend_config = AuraBackendConfig::new(box_address, user, password);
        backend_config.upnp_port = self.effective_upnp_port();
        backend_config.device_index = self.config.device_index;
        backend_config.busid = self.config.busid.clone();
        backend_config.busnum = self.config.busnum;
        backend_config.devnum = self.config.devnum;
        backend_config.speed = self.config.speed.as_u32();
        let weak = self.self_ref.get().cloned();
        let device_index = self.config.device_index;
        backend_config.on_session_lost = Some(Arc::new(move || {
            if let Some(service) = weak.as_ref().and_then(Weak::upgrade) {
                service.schedule_session_recovery(device_index);
            }
        }));
        let backend = AuraBackend::open(&backend_config)
            .map_err(|error| ServiceError::Unavailable(error.to_string()))?;
        Ok(Arc::new(backend))
    }

    fn schedule_session_recovery(&self, index: usize) {
        let Some(service) = self.self_ref.get().and_then(Weak::upgrade) else {
            return;
        };
        std::thread::spawn(move || {
            // Let failed USB/IP request finish before detaching stale host node.
            std::thread::sleep(Duration::from_millis(100));
            service.recover_after_session_loss(index);
        });
    }

    fn recover_after_session_loss(&self, index: usize) {
        let mut devices = self
            .devices
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(device) = devices.get_mut(&index) else {
            return;
        };
        if device.info.state == DeviceState::Recovering || device.info.state == DeviceState::Closed
        {
            return;
        }
        if let Some(attachment) = device.attachment.take() {
            match self.attacher().and_then(|mut attacher| {
                attacher
                    .detach(&attachment)
                    .map_err(|error| ServiceError::Unavailable(error.to_string()))
            }) {
                Ok(()) => {}
                Err(error) => eprintln!("aura-usbd: stale host detach failed: {error}"),
            }
        }
        device.info.state = DeviceState::Failed;
        device.info.port = None;
        drop(devices);
        if let Err(error) = self.recover(index) {
            eprintln!("aura-usbd: automatic recovery failed: {error}");
        }
    }

    fn attach_backend(
        &self,
        backend: &Arc<AuraBackend>,
    ) -> Result<(Attachment, JoinHandle<()>), ServiceError> {
        let exported = backend
            .device()
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        let busid = exported.device.busid().to_string();
        let (mut client, server_stream) =
            UnixStream::pair().map_err(|error| ServiceError::Internal(error.to_string()))?;
        let reader = server_stream
            .try_clone()
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        let server = UsbIpServer::new(Arc::clone(backend), busid.clone());
        let server_thread = std::thread::spawn(move || {
            if let Err(error) = server.handle_connection(Box::new(reader), Box::new(server_stream))
            {
                eprintln!("aura-usbd: USB/IP server: {error}");
            }
        });

        let imported = match import_device(&mut client, &busid) {
            Ok(device) => device,
            Err(error) => {
                drop(client);
                let _ = server_thread.join();
                return Err(error);
            }
        };
        let speed = UsbSpeed::from_u32(imported.speed()).ok_or_else(|| {
            ServiceError::Internal(format!(
                "USB/IP import returned invalid speed {}",
                imported.speed()
            ))
        })?;
        let host_device = Device {
            vid: imported.id_vendor(),
            pid: imported.id_product(),
            bcd_device: imported.bcd_device(),
            device_class: imported.device_class(),
            device_subclass: imported.device_subclass(),
            device_protocol: imported.device_protocol(),
            devid: imported.devid(),
            speed,
        };
        let mut attacher = self.attacher()?;
        let attachment = match attacher.attach(&client, &host_device) {
            Ok(attachment) => attachment,
            Err(error) => {
                drop(client);
                let _ = server_thread.join();
                return Err(ServiceError::Unavailable(error.to_string()));
            }
        };
        // Kernel keeps its own socket reference after attach.
        drop(client);
        Ok((attachment, server_thread))
    }

    fn upnp_client(&self) -> Result<AuraUpnpClient, ServiceError> {
        let box_address = self.require_box_address();
        let (user, password) = self.credentials()?;
        Ok(AuraUpnpClient::with_port(
            box_address,
            self.effective_upnp_port(),
            user,
            password,
        ))
    }

    fn local_devices(&self) -> Vec<DeviceInfo> {
        let devices = self
            .devices
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if devices.is_empty() {
            return vec![closed_info(self.config.device_index)];
        }
        devices.values().map(|device| device.info.clone()).collect()
    }

    fn toggle_aura(&self) -> Result<(), ServiceError> {
        let box_address = self.require_box_address();
        let (user, password) = self.credentials()?;
        let client = AuraRestartClient::new(box_address, user, password);
        client
            .restart()
            .map_err(|error| ServiceError::Unavailable(format!("AURA restart failed: {error}")))
    }

    fn recover_backend(&self) -> Result<Arc<AuraBackend>, ServiceError> {
        let mut toggles = 0u32;
        let mut last_error = "recovery did not run".to_string();
        for attempt in 0..3 {
            let mut upnp = self.upnp_client()?;
            let list = upnp.list_info().map_err(|error| {
                ServiceError::Unavailable(format!("recovery list info: {error}"))
            })?;
            let number = list
                .get("NewNumber")
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(0);
            if number == 0 {
                return Err(ServiceError::Unavailable(
                    "box reports no devices; physical unplug/replug required".to_string(),
                ));
            }
            let device = upnp
                .device_by_index(self.config.device_index)
                .map_err(|error| {
                    ServiceError::Unavailable(format!("recovery device lookup: {error}"))
                })?;
            let status = device
                .get("NewStatus")
                .and_then(|value| value.trim().parse::<i32>().ok())
                .unwrap_or(0);
            if status != 0 && toggles < MAX_TOGGLES {
                self.toggle_aura()?;
                toggles += 1;
                std::thread::sleep(Duration::from_secs(ATTEMPT_BACKOFF_SECS));
            }

            match self.open_backend() {
                Ok(backend) => return Ok(backend),
                Err(error) => {
                    last_error = error.to_string();
                    if last_error.contains("714") && toggles < MAX_TOGGLES {
                        self.toggle_aura()?;
                        toggles += 1;
                    }
                }
            }
            if attempt < 2 {
                std::thread::sleep(Duration::from_secs(ATTEMPT_BACKOFF_SECS));
            }
        }
        Err(ServiceError::Unavailable(format!(
            "recovery exhausted retries: {last_error}"
        )))
    }
}

impl Drop for LiveService {
    fn drop(&mut self) {
        let mut process = self
            .helper_process
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(child) = process.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl DeviceService for LiveService {
    fn list(&self) -> Result<Vec<DeviceInfo>, ServiceError> {
        let mut upnp = self.upnp_client()?;
        let list = upnp
            .list_info()
            .map_err(|error| ServiceError::Unavailable(format!("AURA list: {error}")))?;
        let number = list
            .get("NewNumber")
            .and_then(|value| value.trim().parse::<usize>().ok())
            .ok_or_else(|| {
                ServiceError::Unavailable("AURA list has no valid NewNumber".to_string())
            })?;
        let local = self.local_devices();
        let mut devices = Vec::with_capacity(number);
        for index in 0..number {
            let values = upnp.device_by_index(index).map_err(|error| {
                ServiceError::Unavailable(format!("AURA device lookup {index}: {error}"))
            })?;
            let local_info = local.iter().find(|device| device.index == index);
            let (box_vid, box_pid) = values
                .get("NewHardwareId")
                .map(|value| parse_hardware_id(value))
                .unwrap_or((None, None));
            let box_status = values
                .get("NewStatus")
                .and_then(|value| value.trim().parse::<u16>().ok());
            devices.push(DeviceInfo {
                index,
                state: local_info
                    .map(|device| device.state)
                    .unwrap_or(DeviceState::Closed),
                busid: local_info.and_then(|device| device.busid.clone()),
                vid: box_vid.or_else(|| local_info.and_then(|device| device.vid)),
                pid: box_pid.or_else(|| local_info.and_then(|device| device.pid)),
                port: local_info.and_then(|device| device.port),
                speed: local_info.and_then(|device| device.speed),
                box_status,
                name: values.get("NewName").cloned(),
                manufacturer: values.get("NewManufacturer").cloned(),
                transferred: local_info.is_some_and(|device| device.transferred),
            });
        }
        Ok(devices)
    }

    fn up(&self, index: usize) -> Result<DeviceInfo, ServiceError> {
        let mut _guard = Some(self.acquire_lifecycle());
        if index != self.config.device_index {
            return Err(ServiceError::NotFound(format!(
                "device index {index}; configured index is {}",
                self.config.device_index
            )));
        }
        enum NextAction {
            Reattach(Arc<AuraBackend>),
            Recover,
            Continue,
        }
        let next_action = {
            let devices = self
                .devices
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match devices.get(&index) {
                Some(device) if device.info.state == DeviceState::Attached => {
                    return Ok(device.info.clone());
                }
                Some(device) if device.info.state == DeviceState::Detached => {
                    match device.backend.clone() {
                        Some(backend) => NextAction::Reattach(backend),
                        None => NextAction::Recover,
                    }
                }
                Some(device) if device.info.state == DeviceState::Failed => NextAction::Recover,
                _ => NextAction::Continue,
            }
        };
        match next_action {
            NextAction::Reattach(backend) => {
                let configuration = backend
                    .device()
                    .map_err(|error| ServiceError::Internal(error.to_string()))?
                    .device
                    .configuration_value();
                if let Err(error) = backend.device_start() {
                    eprintln!("aura-usbd: device restart failed: {error}");
                    drop(_guard.take());
                    return self.recover(index);
                }
                if let Err(error) = backend.set_configuration(configuration) {
                    eprintln!("aura-usbd: interface re-claim failed: {error}");
                    drop(_guard.take());
                    return self.recover(index);
                }
                let (attachment, server_thread) = self.attach_backend(&backend)?;
                let mut devices = self
                    .devices
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let device = devices
                    .get_mut(&index)
                    .ok_or_else(|| ServiceError::NotFound("device".to_string()))?;
                device.attachment = Some(attachment);
                device.info.state = DeviceState::Attached;
                device.info.port = Some(attachment.port);
                device.info.transferred = backend.transferred();
                device.server_threads.push(server_thread);
                return Ok(device.info.clone());
            }
            NextAction::Recover => {
                drop(_guard.take());
                return self.recover(index);
            }
            NextAction::Continue => {}
        }

        let mut devices = self
            .devices
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(device) = devices.get_mut(&index) {
            let Some(backend) = device.backend.as_ref() else {
                return Err(ServiceError::Unavailable(
                    "device has no live session; run recover first".to_string(),
                ));
            };
            let (attachment, server_thread) = self.attach_backend(backend)?;
            device.attachment = Some(attachment);
            device.info.state = DeviceState::Attached;
            device.info.port = Some(attachment.port);
            device.info.transferred = backend.transferred();
            device.server_threads.push(server_thread);
            return Ok(device.info.clone());
        }
        let backend = self.recover_backend()?;
        let exported = backend
            .device()
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        let mut info = DeviceInfo {
            index,
            state: DeviceState::Connecting,
            busid: Some(exported.device.busid().to_string()),
            vid: Some(exported.device.id_vendor()),
            pid: Some(exported.device.id_product()),
            port: None,
            speed: Some(exported.device.speed()),
            box_status: None,
            name: None,
            manufacturer: None,
            transferred: backend.transferred(),
        };
        let (attachment, server_thread) = self.attach_backend(&backend)?;
        info.state = DeviceState::Attached;
        info.port = Some(attachment.port);
        info.transferred = backend.transferred();
        devices.insert(
            index,
            LiveDevice {
                backend: Some(backend),
                attachment: Some(attachment),
                info,
                server_threads: vec![server_thread],
            },
        );
        Ok(devices.get(&index).expect("inserted device").info.clone())
    }

    fn down(&self, index: usize) -> Result<DeviceInfo, ServiceError> {
        let _guard = self.acquire_lifecycle();
        let mut devices = self
            .devices
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(device) = devices.get_mut(&index) else {
            if index == self.config.device_index {
                return Ok(closed_info(index));
            }
            return Err(ServiceError::NotFound("device".to_string()));
        };
        if let Some(attachment) = device.attachment.take() {
            let mut attacher = self.attacher()?;
            attacher
                .detach(&attachment)
                .map_err(|error| ServiceError::Unavailable(error.to_string()))?;
        }
        device.info.state = DeviceState::Detached;
        device.info.port = None;
        device.info.transferred = device
            .backend
            .as_ref()
            .is_some_and(|backend| backend.transferred());
        device.server_threads.clear();
        Ok(device.info.clone())
    }

    fn status(&self) -> Result<DaemonStatus, ServiceError> {
        Ok(DaemonStatus {
            healthy: true,
            devices: self.local_devices(),
            auth: self.current_auth()?,
        })
    }

    fn info(&self, index: usize) -> Result<DeviceInfo, ServiceError> {
        let devices = self
            .devices
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(device) = devices.get(&index) {
            return Ok(device.info.clone());
        }
        if index == self.config.device_index {
            return Ok(closed_info(index));
        }
        Err(ServiceError::NotFound("device".to_string()))
    }

    fn recover(&self, index: usize) -> Result<DeviceInfo, ServiceError> {
        let _guard = self.acquire_lifecycle();
        if index != self.config.device_index {
            return Err(ServiceError::NotFound(format!(
                "device index {index}; configured index is {}",
                self.config.device_index
            )));
        }

        let had_device = {
            let mut devices = self
                .devices
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match devices.get_mut(&index) {
                Some(device) => {
                    if !matches!(
                        device.info.state,
                        DeviceState::Closed | DeviceState::Detached | DeviceState::Failed
                    ) {
                        return Err(ServiceError::Invalid(
                            "recover requires detached device".to_string(),
                        ));
                    }
                    device.backend.take();
                    device.attachment = None;
                    device.info.state = DeviceState::Recovering;
                    device.info.port = None;
                    device.server_threads.clear();
                    true
                }
                None => false,
            }
        };

        let backend = match self.recover_backend() {
            Ok(backend) => backend,
            Err(error) => {
                if had_device {
                    let mut devices = self
                        .devices
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    if let Some(device) = devices.get_mut(&index) {
                        device.info.state = DeviceState::Failed;
                    }
                }
                return Err(error);
            }
        };
        let exported = backend
            .device()
            .map_err(|error| ServiceError::Internal(error.to_string()))?;
        let (attachment, server_thread) = match self.attach_backend(&backend) {
            Ok(result) => result,
            Err(error) => {
                let mut devices = self
                    .devices
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let info = DeviceInfo {
                    index,
                    state: DeviceState::Detached,
                    busid: Some(exported.device.busid().to_string()),
                    vid: Some(exported.device.id_vendor()),
                    pid: Some(exported.device.id_product()),
                    port: None,
                    speed: Some(exported.device.speed()),
                    box_status: None,
                    name: None,
                    manufacturer: None,
                    transferred: backend.transferred(),
                };
                devices.insert(
                    index,
                    LiveDevice {
                        backend: Some(backend),
                        attachment: None,
                        info,
                        server_threads: Vec::new(),
                    },
                );
                return Err(error);
            }
        };

        let mut devices = self
            .devices
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let info = DeviceInfo {
            index,
            state: DeviceState::Attached,
            busid: Some(exported.device.busid().to_string()),
            vid: Some(exported.device.id_vendor()),
            pid: Some(exported.device.id_product()),
            port: Some(attachment.port),
            speed: Some(exported.device.speed()),
            box_status: None,
            name: None,
            manufacturer: None,
            transferred: backend.transferred(),
        };
        devices.insert(
            index,
            LiveDevice {
                backend: Some(backend),
                attachment: Some(attachment),
                info: info.clone(),
                server_threads: vec![server_thread],
            },
        );
        Ok(info)
    }

    /// Verify credentials before activating or persisting them.
    fn login(&self, request: LoginRequest) -> Result<AuthStatus, ServiceError> {
        self.login_with(request, |user, password, host| {
            AuraRestartClient::new(host, user, password)
                .verify_credentials()
                .map_err(|error| match error {
                    AuraRestartError::InvalidCredentials => {
                        ServiceError::Invalid(error.to_string())
                    }
                    _ => {
                        ServiceError::Unavailable(format!("verify FRITZ!Box credentials: {error}"))
                    }
                })
        })
    }
    fn logout(&self) -> Result<AuthStatus, ServiceError> {
        self.manager
            .logout()
            .map_err(|error| ServiceError::Unavailable(error.to_string()))?;
        self.current_auth()
    }

    fn auth_status(&self) -> Result<AuthStatus, ServiceError> {
        self.current_auth()
    }
}

fn parse_hardware_id(value: &str) -> (Option<u16>, Option<u16>) {
    let mut fields = value.split(';').map(str::trim);
    let vid = fields
        .next()
        .and_then(|field| field.strip_prefix("0x"))
        .and_then(|field| u16::from_str_radix(field, 16).ok());
    let pid = fields
        .next()
        .and_then(|field| field.strip_prefix("0x"))
        .and_then(|field| u16::from_str_radix(field, 16).ok());
    (vid, pid)
}

fn closed_info(index: usize) -> DeviceInfo {
    DeviceInfo {
        index,
        state: DeviceState::Closed,
        busid: None,
        vid: None,
        pid: None,
        port: None,
        speed: None,
        box_status: None,
        name: None,
        manufacturer: None,
        transferred: false,
    }
}

fn import_device(stream: &mut UnixStream, busid: &str) -> Result<UsbDevice, ServiceError> {
    let mut request = OpCommon::new(oc::IMPORT, 0).to_wire().to_vec();
    let mut encoded_busid = [0u8; 32];
    let bytes = busid.as_bytes();
    if bytes.len() >= encoded_busid.len() {
        return Err(ServiceError::Internal("USB/IP bus id too long".to_string()));
    }
    encoded_busid[..bytes.len()].copy_from_slice(bytes);
    request.extend_from_slice(&encoded_busid);
    stream
        .write_all(&request)
        .map_err(|error| ServiceError::Internal(error.to_string()))?;
    let mut common = [0u8; 8];
    stream
        .read_exact(&mut common)
        .map_err(|error| ServiceError::Internal(error.to_string()))?;
    let common = OpCommon::from_wire(common);
    if common.code() != oc::REP_IMPORT || common.status() != 0 {
        return Err(ServiceError::Unavailable(format!(
            "USB/IP import failed with status {}",
            common.status()
        )));
    }
    let mut device = [0u8; 312];
    stream
        .read_exact(&mut device)
        .map_err(|error| ServiceError::Internal(error.to_string()))?;
    Ok(UsbDevice::from_wire(device))
}

/// Default helper executable path used by packaging.
pub const DEFAULT_PRIV_HELPER_PATH: &str = "/usr/libexec/fbox-usb-priv";

/// Build helper launch command for current user socket.
pub fn helper_command(helper_path: &PathBuf, socket_path: &PathBuf) -> std::process::Command {
    let mut command = std::process::Command::new("pkexec");
    command.arg(helper_path);
    command.arg("--serve");
    command.arg("--socket");
    command.arg(socket_path);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::CredentialStore;
    use usbip::server::{BackendError, ExportedDevice, UrbBackend, UrbCompletion, UrbRequest};
    use usbip::wire::UsbInterface;

    fn test_service(store: CredentialStore, path: PathBuf) -> LiveService {
        let config = LiveConfig {
            box_address: Some("192.0.2.1:49000".parse().expect("address")),
            upnp_port: 49000,
            device_index: 0,
            busid: "1-1".to_string(),
            busnum: 1,
            devnum: 2,
            speed: UsbSpeed::High,
            attach_mode: AttachMode::Helper,
        };
        LiveService::with_manager(config, Arc::new(CredentialManager::new(store, path)))
    }

    fn login_request(user: &str, password: &str, host: &str) -> LoginRequest {
        LoginRequest {
            user: Some(user.to_string()),
            password: password.to_string(),
            host: Some(host.parse().expect("host")),
            save: true,
        }
    }

    struct StaticBackend {
        device: UsbDevice,
    }

    impl UrbBackend for StaticBackend {
        fn device(&self) -> Result<ExportedDevice, BackendError> {
            Ok(ExportedDevice {
                device: self.device.clone(),
                interfaces: vec![UsbInterface::new(0xff, 0, 0)],
            })
        }

        fn submit(&self, _request: &UrbRequest) -> Result<UrbCompletion, BackendError> {
            Ok(UrbCompletion::success(Vec::new()))
        }
    }

    #[test]
    fn verified_login_activates_candidate() {
        let service = test_service(CredentialStore::None, PathBuf::from("/unused"));
        let auth = service
            .login_with(
                login_request("alice", "test-secret", "192.0.2.10:49000"),
                |user, password, host| {
                    assert_eq!(user, "alice");
                    assert_eq!(password, "test-secret");
                    assert_eq!(host, "192.0.2.10:49000".parse().expect("host"));
                    Ok(())
                },
            )
            .expect("login");
        assert!(auth.logged_in);
        assert_eq!(auth.user.as_deref(), Some("alice"));
        assert_eq!(auth.host, Some("192.0.2.10:49000".parse().expect("host")));
    }

    #[test]
    fn rejected_login_preserves_existing_credentials() {
        let service = test_service(CredentialStore::None, PathBuf::from("/unused"));
        service
            .login_with(
                login_request("alice", "test-secret", "192.0.2.10:49000"),
                |_, _, _| Ok(()),
            )
            .expect("initial login");
        let result = service.login_with(
            login_request("bob", "wrong-secret", "192.0.2.11:49000"),
            |_, _, _| Err(ServiceError::Invalid("rejected".to_string())),
        );
        assert!(matches!(result, Err(ServiceError::Invalid(_))));
        let auth = service.auth_status().expect("auth");
        assert_eq!(auth.user.as_deref(), Some("alice"));
        assert_eq!(auth.host, Some("192.0.2.10:49000".parse().expect("host")));
    }

    #[test]
    fn rejected_login_does_not_create_credential_file() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "fbox-login-rejected-{}-{nanos}",
            std::process::id()
        ));
        let path = dir.join("credentials");
        let service = test_service(CredentialStore::File, path.clone());
        let result = service.login_with(
            login_request("alice", "wrong-secret", "192.0.2.10:49000"),
            |_, _, _| Err(ServiceError::Invalid("rejected".to_string())),
        );
        assert!(result.is_err());
        let exists = path.exists();
        let _ = std::fs::remove_dir_all(dir);
        assert!(!exists);
    }

    #[test]
    fn import_handshake_reads_exported_device() {
        let device = UsbDevice::new(
            "/sys/devices/platform/vhci_hcd.0/usb1/1-1",
            "1-1",
            1,
            2,
            3,
            0x04a9,
            0x1904,
            0x0603,
            0xff,
            0,
            0,
            1,
            1,
            1,
        )
        .expect("device");
        let backend = Arc::new(StaticBackend {
            device: device.clone(),
        });
        let (mut client, server_stream) = UnixStream::pair().expect("socketpair");
        let reader = server_stream.try_clone().expect("clone");
        let server = UsbIpServer::new(backend, "1-1");
        let handle = std::thread::spawn(move || {
            server.handle_connection(Box::new(reader), Box::new(server_stream))
        });
        let imported = import_device(&mut client, "1-1").expect("import");
        assert_eq!(imported, device);
        drop(client);
        let _ = handle.join();
    }

    #[test]
    fn box_hardware_id_yields_usb_ids() {
        assert_eq!(
            parse_hardware_id("0x04A9;0x1904;0x0603"),
            (Some(0x04a9), Some(0x1904))
        );
        assert_eq!(parse_hardware_id("malformed"), (None, None));
    }

    #[test]
    fn helper_command_has_fixed_operation_and_socket() {
        let command = helper_command(
            &PathBuf::from(DEFAULT_PRIV_HELPER_PATH),
            &PathBuf::from("/run/user/1000/fbox-usb-priv.sock"),
        );
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args.len(), 4);
        assert_eq!(args[1], "--serve");
        assert_eq!(args[2], "--socket");
    }
}
