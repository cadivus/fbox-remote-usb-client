//! Desktop tray UI for the remote USB device.
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use aura_usbd::{
    default_socket_path, AuthStatus, CredentialSource, DeviceInfo, DeviceState, RpcClient,
    RpcClientError,
};
use crossbeam_channel::{unbounded, Receiver, Sender};
use eframe::egui;
use tray_icon::menu::{MenuEvent, MenuId, MenuItem};
use tray_icon::{TrayIconBuilder, TrayIconEvent};

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
enum Command {
    Refresh,
    Up(usize),
    Down(usize),
    Recover(usize),
    Login,
    Logout,
    Show,
    Quit,
}

#[derive(Debug)]
enum Outcome {
    List(Vec<DeviceInfo>),
    Device(DeviceInfo),
    /// `auth_status`/`login`/`logout` response.
    Auth(AuthStatus),
    /// Daemon socket exists but no daemon is listening (or socket is missing).
    DaemonUnavailable(String),
    Error(String),
}

#[derive(Debug)]
struct WorkResult {
    outcome: Outcome,
}

struct TrayApp {
    client: RpcClient,
    devices: Vec<DeviceInfo>,
    commands: Receiver<Command>,
    result_tx: Sender<WorkResult>,
    result_rx: Receiver<WorkResult>,
    error: Option<String>,
    busy: bool,
    exit: bool,
    next_refresh: Instant,
    auth: Option<AuthStatus>,
    auth_polled: bool,
    daemon_unreachable: bool,
    daemon_error: Option<String>,
    login_user: String,
    login_password: String,
}

impl TrayApp {
    fn new(
        client: RpcClient,
        commands: Receiver<Command>,
        result_tx: Sender<WorkResult>,
        result_rx: Receiver<WorkResult>,
    ) -> Self {
        let now = Instant::now();
        Self {
            client,
            devices: Vec::new(),
            commands,
            result_tx,
            result_rx,
            error: None,
            busy: false,
            exit: false,
            next_refresh: now,
            auth: None,
            auth_polled: false,
            daemon_unreachable: false,
            daemon_error: None,
            login_user: String::new(),
            login_password: String::new(),
        }
    }

    fn spawn(&mut self, closure: impl FnOnce() + Send + 'static) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        std::thread::spawn(closure);
    }

    /// Poll `auth_status` to learn whether a credential is active.
    fn start_auth(&mut self) {
        let client = self.client.clone();
        let results = self.result_tx.clone();
        self.spawn(move || {
            let outcome = match client.call("auth_status", None) {
                Ok(value) => match decode_auth_status(value) {
                    Ok(status) => Outcome::Auth(status),
                    Err(error) => Outcome::Error(error),
                },
                Err(error) => rpc_outcome(error),
            };
            let _ = results.send(WorkResult { outcome });
        });
    }

    fn start_login(&mut self, user: String, password: String, save: bool) {
        let client = self.client.clone();
        let results = self.result_tx.clone();
        let params = serde_json::json!({
            "user": user,
            "password": password,
            "save": save,
        });
        self.spawn(move || {
            let outcome = match client.call_params("login", params) {
                Ok(value) => match decode_auth_status(value) {
                    Ok(status) => Outcome::Auth(status),
                    Err(error) => Outcome::Error(error),
                },
                Err(error) => rpc_outcome(error),
            };
            let _ = results.send(WorkResult { outcome });
        });
    }

    fn start_logout(&mut self) {
        let client = self.client.clone();
        let results = self.result_tx.clone();
        self.spawn(move || {
            let outcome = match client.call("logout", None) {
                Ok(value) => match decode_auth_status(value) {
                    Ok(status) => Outcome::Auth(status),
                    Err(error) => Outcome::Error(error),
                },
                Err(error) => rpc_outcome(error),
            };
            let _ = results.send(WorkResult { outcome });
        });
    }

    fn start_work(&mut self, method: &str, index: Option<usize>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let client = self.client.clone();
        let results = self.result_tx.clone();
        let method = method.to_string();
        std::thread::spawn(move || {
            let outcome = match client.call(&method, index) {
                Ok(value) if method == "list" => match serde_json::from_value(value) {
                    Ok(devices) => Outcome::List(devices),
                    Err(error) => Outcome::Error(format!("decode device list: {error}")),
                },
                Ok(value) => match serde_json::from_value(value) {
                    Ok(device) => Outcome::Device(device),
                    Err(error) => Outcome::Error(format!("decode device: {error}")),
                },
                Err(error) => rpc_outcome(error),
            };
            let _ = results.send(WorkResult { outcome });
        });
    }

    fn apply_result(&mut self, result: WorkResult) {
        self.busy = false;
        match result.outcome {
            Outcome::List(devices) => {
                self.devices = devices;
                self.daemon_unreachable = false;
                self.daemon_error = None;
            }
            Outcome::Auth(status) => {
                self.auth = Some(status);
                self.daemon_unreachable = false;
                self.daemon_error = None;
            }
            Outcome::Device(device) => {
                self.daemon_unreachable = false;
                self.daemon_error = None;
                if let Some(existing) = self
                    .devices
                    .iter_mut()
                    .find(|existing| existing.index == device.index)
                {
                    *existing = device;
                } else {
                    self.devices.push(device);
                }
                self.devices.sort_by_key(|device| device.index);
            }
            Outcome::DaemonUnavailable(error) => {
                self.daemon_unreachable = true;
                self.daemon_error = Some(error);
            }
            Outcome::Error(error) => {
                self.daemon_unreachable = false;
                self.error = Some(error);
            }
        }
        self.next_refresh = Instant::now() + REFRESH_INTERVAL;
    }

    fn handle_command(&mut self, command: Command, ctx: &egui::Context) {
        match command {
            Command::Refresh => self.start_work("list", None),
            Command::Up(index) => self.start_work("up", Some(index)),
            Command::Down(index) => self.start_work("down", Some(index)),
            Command::Recover(index) => self.start_work("recover", Some(index)),
            Command::Login => ctx.send_viewport_cmd(egui::ViewportCommand::Focus),
            Command::Logout => self.start_logout(),
            Command::Show => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            Command::Quit => {
                self.exit = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// First-run auth probe and periodic list refresh.
    fn poll(&mut self) {
        if !self.auth_polled {
            self.auth_polled = true;
            self.start_auth();
            return;
        }
        if !self.busy && Instant::now() >= self.next_refresh {
            if self.daemon_unreachable {
                self.start_auth();
            } else {
                self.start_work("list", None);
            }
        }
    }
}

impl eframe::App for TrayApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(command) = self.commands.try_recv() {
            self.handle_command(command, ctx);
        }
        while let Ok(result) = self.result_rx.try_recv() {
            self.apply_result(result);
        }
        self.poll();

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("FBox Remote USB");

            if self.daemon_unreachable {
                ui.separator();
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    "Daemon unreachable — credentials cannot be checked yet.",
                );
                if let Some(error) = &self.daemon_error {
                    ui.label(error);
                }
                ui.label(format!("Socket: {}", self.client.socket_path().display()));
                ui.label(
                    "Start aura-usbd, then retry. Example: \
                     systemctl --user start aura-usbd.service",
                );
                if ui
                    .add_enabled(!self.busy, egui::Button::new("Retry daemon"))
                    .clicked()
                {
                    self.start_auth();
                }
            } else {
                let logged_in = self.auth.as_ref().is_some_and(|status| status.logged_in);
                if !logged_in {
                    // Inline first-run login form.
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label("User:");
                        ui.add(egui::TextEdit::singleline(&mut self.login_user));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Password:");
                        ui.add(egui::TextEdit::singleline(&mut self.login_password).password(true));
                        if ui
                            .add_enabled(!self.busy, egui::Button::new("Login"))
                            .clicked()
                        {
                            let user = self.login_user.trim().to_string();
                            let password = std::mem::take(&mut self.login_password);
                            if !user.is_empty() && !password.is_empty() {
                                self.start_login(user, password, true);
                            }
                        }
                        if self.busy {
                            ui.add(egui::Spinner::new());
                        }
                    });
                    ui.label("Credential is stored owner-only (0600) by the daemon.");
                } else if self
                    .auth
                    .as_ref()
                    .is_some_and(|status| status.source == CredentialSource::Environment)
                {
                    ui.separator();
                    ui.label("Credentials are managed by the daemon environment.");
                }
            }

            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.busy, egui::Button::new("Refresh"))
                    .clicked()
                {
                    self.start_work("list", None);
                }
                if self.busy {
                    ui.add(egui::Spinner::new());
                }
            });

            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if self.devices.is_empty() && !self.busy && !self.daemon_unreachable {
                ui.label("No USB devices reported by FRITZ!Box.");
            }

            let devices = self.devices.clone();
            for device in &devices {
                ui.separator();
                let title = device
                    .name
                    .clone()
                    .or_else(|| device.manufacturer.clone())
                    .unwrap_or_else(|| format!("USB device {}", device.index));
                ui.heading(title);
                ui.label(format!(
                    "State: {} | Box claim: {}",
                    state_label(device.state),
                    device
                        .box_status
                        .map(|status| status.to_string())
                        .unwrap_or_else(|| "unknown".to_string())
                ));
                if let (Some(vid), Some(pid)) = (device.vid, device.pid) {
                    ui.label(format!("USB ID: {vid:04x}:{pid:04x}"));
                }

                ui.horizontal(|ui| {
                    let can_connect = !matches!(
                        device.state,
                        DeviceState::Attached | DeviceState::Connecting
                    );
                    if ui
                        .add_enabled(!self.busy && can_connect, egui::Button::new("Connect"))
                        .clicked()
                    {
                        self.start_work("up", Some(device.index));
                    }
                    if ui
                        .add_enabled(
                            !self.busy && device.state == DeviceState::Attached,
                            egui::Button::new("Disconnect"),
                        )
                        .clicked()
                    {
                        self.start_work("down", Some(device.index));
                    }
                    if ui
                        .add_enabled(
                            !self.busy && device.state == DeviceState::Failed,
                            egui::Button::new("Recover claim"),
                        )
                        .clicked()
                    {
                        self.start_work("recover", Some(device.index));
                    }
                });
            }
        });

        if self.exit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

fn state_label(state: DeviceState) -> &'static str {
    match state {
        DeviceState::Closed => "closed",
        DeviceState::Connecting => "connecting",
        DeviceState::Attached => "attached",
        DeviceState::Detached => "detached",
        DeviceState::Recovering => "recovering",
        DeviceState::Failed => "failed",
    }
}

fn decode_auth_status(value: serde_json::Value) -> Result<AuthStatus, String> {
    serde_json::from_value(value).map_err(|error| format!("decode auth status: {error}"))
}

fn rpc_outcome(error: RpcClientError) -> Outcome {
    if error.is_daemon_unavailable() {
        Outcome::DaemonUnavailable(error.to_string())
    } else {
        Outcome::Error(error.to_string())
    }
}

fn command_for_menu(id: &MenuId) -> Command {
    match id.0.as_str() {
        "refresh" => Command::Refresh,
        "connect" => Command::Up(0),
        "disconnect" => Command::Down(0),
        "recover" => Command::Recover(0),
        "login" => Command::Login,
        "logout" => Command::Logout,
        "quit" => Command::Quit,
        _ => Command::Refresh,
    }
}

fn make_icon() -> tray_icon::Icon {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            if dx * dx + dy * dy <= 15.0 * 15.0 {
                let offset = (y * SIZE + x) * 4;
                rgba[offset..offset + 4].copy_from_slice(&[0, 145, 70, 255]);
            }
        }
    }
    // White USB plug glyph.
    for y in 8..19 {
        for x in 11..21 {
            let offset = (y * SIZE + x) * 4;
            rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
    }
    for x in 13..19 {
        for y in 4..8 {
            let offset = (y * SIZE + x) * 4;
            rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
    }
    tray_icon::Icon::from_rgba(rgba, SIZE as u32, SIZE as u32).expect("tray icon")
}

#[cfg(target_os = "linux")]
fn start_tray(commands: Sender<Command>) -> Result<(), String> {
    use tray_icon::menu::Menu;

    let (ready_tx, ready_rx) = unbounded::<Result<(), String>>();
    let command_tx = commands.clone();
    std::thread::spawn(move || {
        if let Err(error) = gtk::init() {
            let _ = ready_tx.send(Err(format!("initialize GTK: {error}")));
            return;
        }
        let menu = Menu::new();
        let refresh = MenuItem::new("Refresh", true, None);
        let connect = MenuItem::new("Connect device", true, None);
        let disconnect = MenuItem::new("Disconnect device", true, None);
        let recover = MenuItem::new("Recover claim", true, None);
        let login = MenuItem::new("Login", true, None);
        let logout = MenuItem::new("Logout", true, None);
        let quit = MenuItem::new("Quit", true, None);
        for item in [
            &refresh,
            &connect,
            &disconnect,
            &recover,
            &login,
            &logout,
            &quit,
        ] {
            if let Err(error) = menu.append(item) {
                let _ = ready_tx.send(Err(format!("build tray menu: {error}")));
                return;
            }
        }

        let menu_tx = command_tx.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let _ = menu_tx.send(command_for_menu(&event.id));
        }));
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                ..
            } = event
            {
                let _ = command_tx.send(Command::Show);
            }
        }));

        let result = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon(make_icon())
            .with_tooltip("FBox Remote USB Client")
            .build();
        match result {
            Ok(_tray_icon) => {
                let _ = ready_tx.send(Ok(()));
                gtk::main();
            }
            Err(error) => {
                let _ = ready_tx.send(Err(format!("create tray icon: {error}")));
            }
        }
    });

    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|error| format!("tray startup: {error}"))?
}

#[cfg(not(target_os = "linux"))]
fn start_tray(_commands: Sender<Command>) -> Result<(), String> {
    Err("fbox-tray currently supports Linux only".to_string())
}

fn usage() -> &'static str {
    "usage: fbox-tray [--socket PATH]\n\
      \n\
     FBox Remote USB Client system tray. Daemon socket defaults to\n\
      $XDG_RUNTIME_DIR/fbox-usb/aura-usbd.sock, then\n\
      $XDG_CACHE_HOME/fbox-usb/aura-usbd.sock, then ~/.cache/fbox-usb/aura-usbd.sock.\n"
}

fn parse_args(args: &[String]) -> Result<PathBuf, String> {
    let mut socket = None;
    let mut position = 0;
    while position < args.len() {
        match args[position].as_str() {
            "--socket" => {
                position += 1;
                socket = Some(PathBuf::from(
                    args.get(position)
                        .ok_or_else(|| "--socket needs a path".to_string())?,
                ));
            }
            "--help" | "-h" => return Err(usage().to_string()),
            option => return Err(format!("unknown option {option:?}\n{}", usage())),
        }
        position += 1;
    }
    match socket {
        Some(socket) => Ok(socket),
        None => default_socket_path().map_err(|error| error.to_string()),
    }
}

fn run(socket: PathBuf) -> Result<(), String> {
    let (command_tx, command_rx) = unbounded();
    let (result_tx, result_rx) = unbounded();
    start_tray(command_tx)?;

    let client = RpcClient::new(socket);
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([460.0, 300.0])
        .with_min_inner_size([380.0, 220.0]);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "FBox Remote USB",
        options,
        Box::new(move |_cc| Box::new(TrayApp::new(client, command_rx, result_tx, result_rx))),
    )
    .map_err(|error| format!("run desktop client: {error}"))?;
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let socket = match parse_args(&args) {
        Ok(socket) => socket,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    match run(socket) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fbox-tray: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_daemon_commands() {
        assert!(matches!(
            command_for_menu(&MenuId::new("connect")),
            Command::Up(0)
        ));
        assert!(matches!(
            command_for_menu(&MenuId::new("disconnect")),
            Command::Down(0)
        ));
        assert!(matches!(
            command_for_menu(&MenuId::new("login")),
            Command::Login
        ));
        assert!(matches!(
            command_for_menu(&MenuId::new("logout")),
            Command::Logout
        ));
        assert!(matches!(
            command_for_menu(&MenuId::new("quit")),
            Command::Quit
        ));
    }

    #[test]
    fn default_socket_uses_daemon_location() {
        let args = parse_args(&[]).expect("socket");
        assert!(args.ends_with("fbox-usb/aura-usbd.sock"));
    }

    #[test]
    fn auth_status_response_is_decoded_from_flat_rpc_result() {
        let status = decode_auth_status(serde_json::json!({
            "logged_in": true,
            "user": "alice",
            "source": "file",
            "session_active": false,
        }))
        .expect("auth status");
        assert!(status.logged_in);
        assert_eq!(status.user.as_deref(), Some("alice"));
        assert_eq!(status.source, CredentialSource::File);
    }

    #[test]
    fn connection_failure_is_classified_as_daemon_unreachable() {
        let error = RpcClientError::Connect {
            path: PathBuf::from("/tmp/aura-usbd.sock"),
            source: std::io::Error::from(std::io::ErrorKind::ConnectionRefused),
        };
        assert!(matches!(rpc_outcome(error), Outcome::DaemonUnavailable(_)));
    }

    #[test]
    fn explicit_socket_is_accepted() {
        let args =
            parse_args(&["--socket".to_string(), "/tmp/aura.sock".to_string()]).expect("socket");
        assert_eq!(args, PathBuf::from("/tmp/aura.sock"));
    }
}
