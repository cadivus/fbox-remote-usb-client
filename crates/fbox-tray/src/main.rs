//! Desktop tray UI for the remote USB device.
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use aura_usbd::{
    default_socket_path, AuthStatus, CredentialSource, DeviceInfo, DeviceState, RpcClient,
    RpcClientError,
};
use crossbeam_channel::{unbounded, Receiver, Sender};
use eframe::egui::{self, Color32, Margin, RichText, Rounding, Stroke};
use tray_icon::menu::{MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIconBuilder, TrayIconEvent};

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const DEFAULT_BOX_HOST: &str = "192.168.178.1";
const DEFAULT_UPNP_PORT: u16 = 49000;
const DAEMON_SERVICE: &str = "aura-usbd.service";

// Accent palette
const ACCENT_GREEN: Color32 = Color32::from_rgb(0, 168, 84);
const ACCENT_BLUE: Color32 = Color32::from_rgb(45, 130, 230);
const ACCENT_AMBER: Color32 = Color32::from_rgb(230, 160, 30);
const ACCENT_RED: Color32 = Color32::from_rgb(220, 65, 65);
const TEXT_MUTED: Color32 = Color32::from_rgb(145, 152, 165);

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
    Autostart(Result<bool, String>),
    Error(String),
}

#[derive(Debug)]
struct WorkResult {
    outcome: Outcome,
    background_generation: Option<u64>,
}

struct TrayApp {
    client: RpcClient,
    devices: Vec<DeviceInfo>,
    commands: Receiver<Command>,
    result_tx: Sender<WorkResult>,
    result_rx: Receiver<WorkResult>,
    error: Option<String>,
    busy: bool,
    refreshing: bool,
    operation_generation: u64,
    exit: bool,
    window_visible: bool,
    next_refresh: Instant,
    auth: Option<AuthStatus>,
    auth_polled: bool,
    daemon_unreachable: bool,
    daemon_error: Option<String>,
    autostart: Option<bool>,
    autostart_polled: bool,
    autostart_error: Option<String>,
    login_host: String,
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
            refreshing: false,
            operation_generation: 0,
            exit: false,
            window_visible: true,
            next_refresh: now,
            auth: None,
            auth_polled: false,
            daemon_unreachable: false,
            daemon_error: None,
            autostart: None,
            autostart_polled: false,
            autostart_error: None,
            login_host: DEFAULT_BOX_HOST.to_string(),
            login_user: String::new(),
            login_password: String::new(),
        }
    }

    fn spawn(&mut self, closure: impl FnOnce() + Send + 'static) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.operation_generation = self.operation_generation.wrapping_add(1);
        self.error = None;
        std::thread::spawn(closure);
    }
    fn start_background(&mut self, operation: impl FnOnce() -> Outcome + Send + 'static) {
        if self.busy || self.refreshing {
            return;
        }
        self.refreshing = true;
        let generation = self.operation_generation;
        let results = self.result_tx.clone();
        std::thread::spawn(move || {
            let outcome = operation();
            let _ = results.send(WorkResult {
                outcome,
                background_generation: Some(generation),
            });
        });
    }

    fn start_background_auth(&mut self) {
        let client = self.client.clone();
        self.start_background(move || auth_outcome(&client));
    }

    fn start_background_refresh(&mut self) {
        let client = self.client.clone();
        self.start_background(move || work_outcome(&client, "list", None));
    }

    /// Poll `auth_status` to learn whether a credential is active.
    fn start_auth(&mut self) {
        let client = self.client.clone();
        let results = self.result_tx.clone();
        self.spawn(move || {
            let outcome = auth_outcome(&client);
            let _ = results.send(WorkResult {
                outcome,
                background_generation: None,
            });
        });
    }

    fn start_service(&mut self) {
        let client = self.client.clone();
        let results = self.result_tx.clone();
        self.spawn(move || {
            let outcome = match start_daemon_service() {
                Ok(()) => auth_outcome(&client),
                Err(error) => Outcome::DaemonUnavailable(error),
            };
            let _ = results.send(WorkResult {
                outcome,
                background_generation: None,
            });
        });
    }

    fn start_autostart_status(&mut self) {
        let results = self.result_tx.clone();
        self.autostart_error = None;
        self.spawn(move || {
            let outcome = Outcome::Autostart(query_daemon_autostart());
            let _ = results.send(WorkResult {
                outcome,
                background_generation: None,
            });
        });
    }

    fn set_autostart(&mut self, enabled: bool) {
        let results = self.result_tx.clone();
        self.autostart_error = None;
        self.spawn(move || {
            let outcome = Outcome::Autostart(set_daemon_autostart(enabled));
            let _ = results.send(WorkResult {
                outcome,
                background_generation: None,
            });
        });
    }

    fn start_login(&mut self, host: String, user: String, password: String, save: bool) {
        let client = self.client.clone();
        let results = self.result_tx.clone();
        let params = serde_json::json!({
            "host": normalize_host(host.trim()),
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
            let _ = results.send(WorkResult {
                outcome,
                background_generation: None,
            });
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
            let _ = results.send(WorkResult {
                outcome,
                background_generation: None,
            });
        });
    }

    fn start_work(&mut self, method: &str, index: Option<usize>) {
        let client = self.client.clone();
        let results = self.result_tx.clone();
        let method = method.to_string();
        self.spawn(move || {
            let outcome = work_outcome(&client, &method, index);
            let _ = results.send(WorkResult {
                outcome,
                background_generation: None,
            });
        });
    }

    fn apply_result(&mut self, result: WorkResult) {
        if let Some(generation) = result.background_generation {
            self.refreshing = false;
            if generation != self.operation_generation {
                self.next_refresh = Instant::now() + REFRESH_INTERVAL;
                return;
            }
        } else {
            self.busy = false;
        }
        match result.outcome {
            Outcome::List(mut devices) => {
                devices.sort_by_key(|device| device.index);
                if self.devices != devices {
                    self.devices = devices;
                }
                self.daemon_unreachable = false;
                self.daemon_error = None;
            }
            Outcome::Auth(status) => {
                if !status.logged_in {
                    self.devices.clear();
                }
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
            Outcome::Autostart(result) => match result {
                Ok(enabled) => self.autostart = Some(enabled),
                Err(error) => self.autostart_error = Some(error),
            },
            Outcome::Error(error) => {
                self.daemon_unreachable = false;
                self.error = Some(error);
            }
        }
        self.next_refresh = Instant::now() + REFRESH_INTERVAL;
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.window_visible = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        self.window_visible = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    fn handle_command(&mut self, command: Command, ctx: &egui::Context) {
        match command {
            Command::Refresh => self.start_work("list", None),
            Command::Up(index) => self.start_work("up", Some(index)),
            Command::Down(index) => self.start_work("down", Some(index)),
            Command::Recover(index) => self.start_work("recover", Some(index)),
            Command::Login => self.show_window(ctx),
            Command::Logout => self.start_logout(),
            Command::Show => self.show_window(ctx),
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
        if !self.autostart_polled && !self.busy && !self.refreshing {
            self.autostart_polled = true;
            self.start_autostart_status();
            return;
        }
        if !self.busy && !self.refreshing && Instant::now() >= self.next_refresh {
            if self.daemon_unreachable {
                self.start_background_auth();
            } else if self.auth.as_ref().is_some_and(|a| a.logged_in) {
                self.start_background_refresh();
            }
        }
    }
}

impl eframe::App for TrayApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Intercept window 'X' button so closing the window hides to the system tray
        // rather than terminating the process. Only allow actual close when `self.exit` is set.
        if ctx.input(|i| i.viewport().close_requested()) && !self.exit {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_window(ctx);
        }

        while let Ok(command) = self.commands.try_recv() {
            self.handle_command(command, ctx);
        }
        while let Ok(result) = self.result_rx.try_recv() {
            self.apply_result(result);
        }
        self.poll();

        // Keep background polling alive even when window is hidden
        if self.exit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));

        if !self.window_visible {
            return;
        }

        let logged_in = self.auth.as_ref().is_some_and(|s| s.logged_in);

        // Top header bar with title, session info, Refresh, and Logout
        egui::TopBottomPanel::top("header_panel")
            .frame(
                egui::Frame::none()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(Margin::symmetric(16.0, 12.0))
                    .stroke(Stroke::new(
                        1.0_f32,
                        ctx.style().visuals.widgets.noninteractive.bg_stroke.color,
                    )),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // Status dot + Title
                    let dot_color = if self.daemon_unreachable {
                        ACCENT_RED
                    } else if logged_in {
                        ACCENT_GREEN
                    } else {
                        ACCENT_AMBER
                    };
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 4.5, dot_color);

                    ui.label(RichText::new("FBox Remote USB").size(17.0).strong());

                    if self.busy {
                        ui.add_space(4.0);
                        ui.add(egui::Spinner::new().size(14.0));
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("⚙ Settings", |ui| {
                            ui.set_min_width(230.0);
                            ui.label(RichText::new("Daemon").strong());
                            let mut enabled = self.autostart.unwrap_or(false);
                            let response = ui.add_enabled(
                                self.autostart.is_some() && !self.busy,
                                egui::Checkbox::new(&mut enabled, "Start automatically on login"),
                            );
                            if response.changed() {
                                self.set_autostart(enabled);
                            }
                            if let Some(error) = &self.autostart_error {
                                ui.label(RichText::new(error).size(11.5).color(ACCENT_RED));
                            } else if self.autostart.is_none() {
                                ui.label(
                                    RichText::new("Autostart status unavailable")
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                            }
                        });

                        // Direct Logout button in window header when logged in
                        if !self.daemon_unreachable && logged_in {
                            let is_env = self
                                .auth
                                .as_ref()
                                .is_some_and(|s| s.source == CredentialSource::Environment);

                            let logout_btn =
                                egui::Button::new(RichText::new("Log out").color(if is_env {
                                    TEXT_MUTED
                                } else {
                                    ACCENT_RED
                                }))
                                .rounding(Rounding::same(6.0));

                            let response = ui.add_enabled(!self.busy && !is_env, logout_btn);
                            if is_env {
                                response.on_hover_text(
                                    "Credentials are managed by daemon environment variables",
                                );
                            } else if response.clicked() {
                                self.start_logout();
                            }

                            if let Some(user) = self.auth.as_ref().and_then(|s| s.user.as_deref()) {
                                ui.label(
                                    RichText::new(format!("@{user}"))
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                            }
                        }

                        if !self.daemon_unreachable && logged_in {
                            let refresh_btn =
                                egui::Button::new("↻ Refresh").rounding(Rounding::same(6.0));
                            if ui.add_enabled(!self.busy, refresh_btn).clicked() {
                                self.start_work("list", None);
                            }
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(ctx.style().visuals.extreme_bg_color)
                    .inner_margin(Margin::same(16.0)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if let Some(error) = &self.error {
                        render_banner(ui, ACCENT_RED, error);
                        ui.add_space(10.0);
                    }

                    if self.daemon_unreachable {
                        render_card(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Daemon Unreachable")
                                        .size(15.0)
                                        .strong()
                                        .color(ACCENT_RED),
                                );
                            });
                            ui.add_space(4.0);
                            if let Some(error) = &self.daemon_error {
                                ui.label(RichText::new(error).size(12.5).color(TEXT_MUTED));
                            }
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(format!(
                                    "Socket: {}",
                                    self.client.socket_path().display()
                                ))
                                .monospace()
                                .size(11.5)
                                .color(TEXT_MUTED),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("Start the service or retry the connection.")
                                    .size(12.5),
                            );
                            ui.add_space(12.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        !self.busy,
                                        egui::Button::new("Start Service")
                                            .min_size(egui::vec2(110.0, 30.0))
                                            .rounding(Rounding::same(6.0)),
                                    )
                                    .clicked()
                                {
                                    self.start_service();
                                }
                                if ui
                                    .add_enabled(
                                        !self.busy,
                                        egui::Button::new("Retry Connection")
                                            .min_size(egui::vec2(130.0, 30.0))
                                            .rounding(Rounding::same(6.0)),
                                    )
                                    .clicked()
                                {
                                    self.start_auth();
                                }
                            });
                        });
                        return;
                    }

                    if !logged_in {
                        render_card(ui, |ui| {
                            ui.label(RichText::new("Sign in to FRITZ!Box").size(15.5).strong());
                            ui.label(
                                RichText::new(
                                    "Credentials are stored owner-only (0600) by the local daemon.",
                                )
                                .size(12.0)
                                .color(TEXT_MUTED),
                            );
                            ui.add_space(12.0);

                            egui::Grid::new("login_grid")
                                .num_columns(2)
                                .spacing([12.0, 10.0])
                                .show(ui, |ui| {
                                    ui.label("Host");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.login_host)
                                            .desired_width(240.0)
                                            .hint_text(DEFAULT_BOX_HOST),
                                    );
                                    ui.end_row();

                                    ui.label("Username");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.login_user)
                                            .desired_width(240.0)
                                            .hint_text("fbox-user"),
                                    );
                                    ui.end_row();

                                    ui.label("Password");
                                    let pw_resp = ui.add(
                                        egui::TextEdit::singleline(&mut self.login_password)
                                            .password(true)
                                            .desired_width(240.0),
                                    );
                                    ui.end_row();

                                    // Allow submitting with Enter key
                                    if pw_resp.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                    {
                                        let host = self.login_host.trim().to_string();
                                        let user = self.login_user.trim().to_string();
                                        let password = std::mem::take(&mut self.login_password);
                                        if !host.is_empty()
                                            && !user.is_empty()
                                            && !password.is_empty()
                                        {
                                            self.start_login(host, user, password, true);
                                        }
                                    }
                                });

                            ui.add_space(14.0);
                            let can_submit = !self.busy
                                && !self.login_host.trim().is_empty()
                                && !self.login_user.trim().is_empty()
                                && !self.login_password.is_empty();

                            let login_btn = egui::Button::new(
                                RichText::new("Sign In").color(Color32::WHITE).strong(),
                            )
                            .fill(ACCENT_GREEN)
                            .min_size(egui::vec2(100.0, 30.0))
                            .rounding(Rounding::same(6.0));

                            if ui.add_enabled(can_submit, login_btn).clicked() {
                                let host = self.login_host.trim().to_string();
                                let user = self.login_user.trim().to_string();
                                let password = std::mem::take(&mut self.login_password);
                                self.start_login(host, user, password, true);
                            }
                        });
                        return;
                    }

                    // Device list
                    if self.devices.is_empty() && !self.busy {
                        render_card(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(16.0);
                                ui.label(RichText::new("No USB devices found").size(14.5).strong());
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(
                                        "Plug a USB device into your FRITZ!Box or click Refresh.",
                                    )
                                    .size(12.5)
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(16.0);
                            });
                        });
                        return;
                    }

                    let devices = self.devices.clone();
                    for device in &devices {
                        render_device_card(ui, device, self.busy, |method, idx| {
                            self.start_work(method, Some(idx));
                        });
                        ui.add_space(10.0);
                    }
                });
            });
    }
}

fn render_card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    let visuals = ui.visuals();
    egui::Frame::none()
        .fill(visuals.panel_fill)
        .stroke(Stroke::new(
            1.0_f32,
            visuals.widgets.noninteractive.bg_stroke.color,
        ))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(14.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn render_banner(ui: &mut egui::Ui, accent: Color32, text: &str) {
    egui::Frame::none()
        .fill(accent.linear_multiply(0.15))
        .stroke(Stroke::new(1.0_f32, accent.linear_multiply(0.5)))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::symmetric(12.0, 8.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(accent).size(12.5));
        });
}

fn render_device_card(
    ui: &mut egui::Ui,
    device: &DeviceInfo,
    busy: bool,
    mut on_action: impl FnMut(&str, usize),
) {
    render_card(ui, |ui| {
        let title = device
            .name
            .clone()
            .or_else(|| device.manufacturer.clone())
            .unwrap_or_else(|| format!("USB Device #{}", device.index));

        ui.horizontal(|ui| {
            ui.label(RichText::new(title).size(14.5).strong());

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (label, color) = state_badge(device.state);
                egui::Frame::none()
                    .fill(color.linear_multiply(0.18))
                    .stroke(Stroke::new(1.0_f32, color.linear_multiply(0.5)))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(Margin::symmetric(8.0, 2.0))
                    .show(ui, |ui| {
                        ui.label(RichText::new(label).size(11.5).strong().color(color));
                    });
            });
        });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if let (Some(vid), Some(pid)) = (device.vid, device.pid) {
                ui.label(
                    RichText::new(format!("ID {vid:04x}:{pid:04x}"))
                        .monospace()
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
                ui.label(RichText::new("•").color(TEXT_MUTED));
            }
            let claim = device
                .box_status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "unknown".to_string());
            ui.label(
                RichText::new(format!("Box claim: {claim}"))
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let can_connect = !matches!(
                device.state,
                DeviceState::Attached | DeviceState::Connecting
            );
            let connect_btn =
                egui::Button::new(RichText::new("Connect").color(if can_connect && !busy {
                    Color32::WHITE
                } else {
                    TEXT_MUTED
                }))
                .fill(if can_connect && !busy {
                    ACCENT_GREEN
                } else {
                    ui.visuals().widgets.inactive.bg_fill
                })
                .rounding(Rounding::same(6.0));

            if ui.add_enabled(!busy && can_connect, connect_btn).clicked() {
                on_action("up", device.index);
            }

            let disconnect_btn = egui::Button::new("Disconnect").rounding(Rounding::same(6.0));
            if ui
                .add_enabled(
                    !busy && device.state == DeviceState::Attached,
                    disconnect_btn,
                )
                .clicked()
            {
                on_action("down", device.index);
            }

            if device.state == DeviceState::Failed {
                let recover_btn =
                    egui::Button::new(RichText::new("Recover Claim").color(ACCENT_AMBER))
                        .rounding(Rounding::same(6.0));
                if ui.add_enabled(!busy, recover_btn).clicked() {
                    on_action("recover", device.index);
                }
            }
        });
    });
}

fn state_badge(state: DeviceState) -> (&'static str, Color32) {
    match state {
        DeviceState::Closed => ("Closed", TEXT_MUTED),
        DeviceState::Connecting => ("Connecting…", ACCENT_BLUE),
        DeviceState::Attached => ("Attached", ACCENT_GREEN),
        DeviceState::Detached => ("Detached", TEXT_MUTED),
        DeviceState::Recovering => ("Recovering…", ACCENT_AMBER),
        DeviceState::Failed => ("Failed", ACCENT_RED),
    }
}

/// Match CLI login: bare hosts use the standard UPnP control port.
fn normalize_host(host: &str) -> String {
    if host.contains(':') {
        host.to_string()
    } else {
        format!("{host}:{DEFAULT_UPNP_PORT}")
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

fn auth_outcome(client: &RpcClient) -> Outcome {
    match client.call("auth_status", None) {
        Ok(value) => match decode_auth_status(value) {
            Ok(status) => Outcome::Auth(status),
            Err(error) => Outcome::Error(error),
        },
        Err(error) => rpc_outcome(error),
    }
}

fn work_outcome(client: &RpcClient, method: &str, index: Option<usize>) -> Outcome {
    match client.call(method, index) {
        Ok(value) if method == "list" => match serde_json::from_value(value) {
            Ok(devices) => Outcome::List(devices),
            Err(error) => Outcome::Error(format!("decode device list: {error}")),
        },
        Ok(value) => match serde_json::from_value(value) {
            Ok(device) => Outcome::Device(device),
            Err(error) => Outcome::Error(format!("decode device: {error}")),
        },
        Err(error) => rpc_outcome(error),
    }
}

fn run_systemctl(args: &[&str]) -> Result<std::process::Output, String> {
    std::process::Command::new("systemctl")
        .args(args)
        .output()
        .map_err(|error| format!("run systemctl: {error}"))
}

fn systemctl_error(action: &str, output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    if detail.is_empty() {
        format!("{action} failed ({})", output.status)
    } else {
        format!("{action}: {detail}")
    }
}

fn start_daemon_service() -> Result<(), String> {
    let action = format!("start {DAEMON_SERVICE}");
    let output = run_systemctl(&["--user", "start", DAEMON_SERVICE])?;
    if output.status.success() {
        Ok(())
    } else {
        Err(systemctl_error(&action, &output))
    }
}

fn parse_autostart_state(state: &str) -> Option<bool> {
    match state {
        "enabled" | "enabled-runtime" => Some(true),
        "disabled" => Some(false),
        _ => None,
    }
}

fn query_daemon_autostart() -> Result<bool, String> {
    let output = run_systemctl(&["--user", "is-enabled", DAEMON_SERVICE])?;
    let state = String::from_utf8_lossy(&output.stdout);
    parse_autostart_state(state.trim())
        .ok_or_else(|| systemctl_error("query daemon autostart", &output))
}

fn set_daemon_autostart(enabled: bool) -> Result<bool, String> {
    let operation = if enabled { "enable" } else { "disable" };
    let action = format!("{operation} {DAEMON_SERVICE}");
    let output = run_systemctl(&["--user", operation, DAEMON_SERVICE])?;
    if !output.status.success() {
        return Err(systemctl_error(&action, &output));
    }
    query_daemon_autostart()
}

fn command_for_menu(id: &MenuId) -> Command {
    match id.0.as_str() {
        "show" => Command::Show,
        "refresh" => Command::Refresh,
        "connect" => Command::Up(0),
        "disconnect" => Command::Down(0),
        "recover" => Command::Recover(0),
        "login" => Command::Login,
        "logout" => Command::Logout,
        "quit" => Command::Quit,
        _ => Command::Show,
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
        let show = MenuItem::with_id("show", "Open FBox Remote USB Client", true, None);
        let refresh = MenuItem::with_id("refresh", "Refresh", true, None);
        let connect = MenuItem::with_id("connect", "Connect device", true, None);
        let disconnect = MenuItem::with_id("disconnect", "Disconnect device", true, None);
        let recover = MenuItem::with_id("recover", "Recover claim", true, None);
        let login = MenuItem::with_id("login", "Login", true, None);
        let logout = MenuItem::with_id("logout", "Logout", true, None);
        let quit = MenuItem::with_id("quit", "Quit", true, None);

        let items: [&dyn tray_icon::menu::IsMenuItem; 11] = [
            &show,
            &PredefinedMenuItem::separator(),
            &refresh,
            &connect,
            &disconnect,
            &recover,
            &PredefinedMenuItem::separator(),
            &login,
            &logout,
            &PredefinedMenuItem::separator(),
            &quit,
        ];

        for item in items {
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

fn configure_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.visuals.window_rounding = Rounding::same(10.0);
    ctx.set_style(style);
}

fn run(socket: PathBuf) -> Result<(), String> {
    let (command_tx, command_rx) = unbounded();
    let (result_tx, result_rx) = unbounded();
    start_tray(command_tx)?;

    let client = RpcClient::new(socket);
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([480.0, 380.0])
        .with_min_inner_size([400.0, 280.0]);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "FBox Remote USB",
        options,
        Box::new(move |cc| {
            configure_style(&cc.egui_ctx);
            Box::new(TrayApp::new(client, command_rx, result_tx, result_rx))
        }),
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

    fn test_app() -> TrayApp {
        let (_command_tx, command_rx) = unbounded();
        let (result_tx, result_rx) = unbounded();
        TrayApp::new(
            RpcClient::new(PathBuf::from("/tmp/aura-usbd.sock")),
            command_rx,
            result_tx,
            result_rx,
        )
    }

    #[test]
    fn menu_ids_map_to_daemon_commands() {
        assert!(matches!(
            command_for_menu(&MenuId::new("show")),
            Command::Show
        ));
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
    fn login_host_defaults_to_standard_upnp_port() {
        assert_eq!(normalize_host("192.168.178.1"), "192.168.178.1:49000");
        assert_eq!(normalize_host("192.168.178.2:49000"), "192.168.178.2:49000");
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
    fn autostart_states_are_decoded() {
        assert_eq!(parse_autostart_state("enabled"), Some(true));
        assert_eq!(parse_autostart_state("enabled-runtime"), Some(true));
        assert_eq!(parse_autostart_state("disabled"), Some(false));
        assert_eq!(parse_autostart_state("masked"), None);
        assert_eq!(parse_autostart_state("not-found"), None);
    }

    #[test]
    fn autostart_error_preserves_daemon_unreachable_state() {
        let mut app = test_app();
        app.daemon_unreachable = true;
        app.busy = true;
        app.apply_result(WorkResult {
            outcome: Outcome::Autostart(Err("systemctl failed".to_string())),
            background_generation: None,
        });
        assert!(app.daemon_unreachable);
        assert!(!app.busy);
        assert_eq!(app.autostart_error.as_deref(), Some("systemctl failed"));
    }

    #[test]
    fn background_work_does_not_toggle_foreground_busy() {
        let mut app = test_app();
        app.start_background(|| Outcome::Autostart(Ok(true)));
        assert!(!app.busy);
        assert!(app.refreshing);
        let result = app
            .result_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("background result");
        app.apply_result(result);
        assert!(!app.refreshing);
        assert_eq!(app.autostart, Some(true));
    }

    #[test]
    fn background_result_preserves_foreground_busy() {
        let mut app = test_app();
        app.busy = true;
        app.refreshing = true;
        app.apply_result(WorkResult {
            outcome: Outcome::Autostart(Ok(true)),
            background_generation: Some(0),
        });
        assert!(app.busy);
        assert!(!app.refreshing);
    }

    #[test]
    fn stale_background_result_is_ignored() {
        let mut app = test_app();
        app.operation_generation = 1;
        app.refreshing = true;
        app.apply_result(WorkResult {
            outcome: Outcome::Error("stale".to_string()),
            background_generation: Some(0),
        });
        assert!(app.error.is_none());
        assert!(!app.refreshing);
    }

    #[test]
    fn explicit_socket_is_accepted() {
        let args =
            parse_args(&["--socket".to_string(), "/tmp/aura.sock".to_string()]).expect("socket");
        assert_eq!(args, PathBuf::from("/tmp/aura.sock"));
    }
}
