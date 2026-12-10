//! Command-line client for the control RPC.
use std::io::BufRead;
use std::path::PathBuf;
use std::process::ExitCode;

use aura_usbd::{default_socket_path, RpcClient, RpcClientError};
const DEFAULT_BOX_HOST: &str = "192.168.178.1";
/// Default UPnP control port appended when a bare host (no `:port`) is given.
const DEFAULT_UPNP_PORT: u16 = 49000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    List,
    Up,
    Down,
    Status,
    Info,
    Recover,
    Login,
    Connect,
    Logout,
    Auth,
}

impl Command {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "list" => Some(Self::List),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "status" => Some(Self::Status),
            "info" => Some(Self::Info),
            "recover" => Some(Self::Recover),
            "login" => Some(Self::Login),
            // `connect` is an interactive first-run alias for `login`.
            "connect" => Some(Self::Connect),
            "logout" => Some(Self::Logout),
            "auth" => Some(Self::Auth),
            _ => None,
        }
    }

    fn rpc_method(self) -> &'static str {
        match self {
            Command::List => "list",
            Command::Up => "up",
            Command::Down => "down",
            Command::Status => "status",
            Command::Info => "info",
            Command::Recover => "recover",
            Command::Login => "login",
            Command::Connect => "login",
            Command::Logout => "logout",
            Command::Auth => "auth_status",
        }
    }

    // Index-taking methods; every other command needs no `--index`.
    fn uses_index(self) -> bool {
        matches!(
            self,
            Command::Up | Command::Down | Command::Info | Command::Recover
        )
    }
}

#[derive(Debug)]
struct Options {
    command: Command,
    index: Option<usize>,
    user: Option<String>,
    host: Option<String>,
    save: bool,
    password_stdin: bool,
    socket: PathBuf,
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        return Err(usage());
    }
    let Some(command_name) = args.first() else {
        return Err(usage());
    };
    let command = Command::parse(command_name)
        .ok_or_else(|| format!("unknown command {command_name:?}\n{}", usage()))?;
    let mut index = None;
    let mut user = None;
    let mut host = None;
    let mut save = true;
    let mut password_stdin = false;
    let mut socket = None;
    let mut position = 1;
    while position < args.len() {
        match args[position].as_str() {
            "--index" => {
                position += 1;
                let value = args.get(position).ok_or("--index needs value")?;
                index = Some(value.parse().map_err(|_| "invalid --index")?);
            }
            "--socket" => {
                position += 1;
                let value = args.get(position).ok_or("--socket needs value")?;
                socket = Some(PathBuf::from(value));
            }
            "--user" => {
                position += 1;
                user = Some(args.get(position).ok_or("--user needs value")?.to_string());
            }
            "--host" => {
                position += 1;
                host = Some(args.get(position).ok_or("--host needs value")?.to_string());
            }
            "--no-save" => save = false,
            "--password-stdin" => password_stdin = true,
            "--json" => {}
            option => return Err(format!("unknown option {option:?}\n{}", usage())),
        }
        position += 1;
    }
    if command.uses_index() && index.is_none() {
        index = Some(0);
    }
    Ok(Options {
        command,
        index,
        user,
        host,
        save,
        password_stdin,
        socket: socket.unwrap_or(default_socket_path().map_err(|error| error.to_string())?),
    })
}

fn usage() -> String {
    concat!(
        "usage: fbox-usb <list|up|down|status|info|recover|login|connect|logout|auth>\n",
        "          [--index N] [--socket PATH] [--user U] [--host H] [--no-save] [--password-stdin]\n",
        "commands:\n",
        "  list      list known USB devices\n",
        "  up        claim, export, and attach device\n",
        "  down      detach device while retaining the AURA session\n",
        "  status    show daemon, device, and auth state\n",
        "  info      show device identity and attachment details\n",
        "  recover   recover a leaked box claim and reattach device\n",
        "  login     bind host + credentials in one step (each prompted as needed)\n",
        "  connect   interactive first-run alias for `login`\n",
        "  logout    drop the stored credential without tearing down a live session\n",
        "  auth      show the current credential source, hiding the password\n",
    )
    .to_string()
}

fn print_value(result: &serde_json::Value) -> ExitCode {
    match serde_json::to_string_pretty(result) {
        Ok(encoded) => {
            println!("{encoded}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("fbox-usb: encode failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match parse_args(&args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    let client = RpcClient::new(options.socket.clone());

    if options.command == Command::Login {
        return handle_login(&client, &options);
    }

    match client.call(options.command.rpc_method(), options.index) {
        Ok(result) => print_value(&result),
        Err(error) => {
            report_rpc_error(&error);
            ExitCode::FAILURE
        }
    }
}

/// Append the default UPnP port when a host is given without one (`ip` -> `ip:49000`).
fn normalize_host(host: &str) -> String {
    if host.contains(":") {
        host.to_string()
    } else {
        format!("{host}:{DEFAULT_UPNP_PORT}")
    }
}
fn prompt_box_host() -> Option<String> {
    use std::io::{self, IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return None;
    }
    print!("FRITZ!Box host [{}]: ", DEFAULT_BOX_HOST);
    io::stdout().flush().ok();
    let mut raw = String::new();
    if io::stdin().lock().read_line(&mut raw).is_err() {
        return None;
    }
    let trimmed = raw
        .strip_suffix("\n")
        .and_then(|s| s.strip_suffix("\r"))
        .unwrap_or(&raw);
    let value = if trimmed.trim().is_empty() {
        DEFAULT_BOX_HOST
    } else {
        trimmed
    };
    Some(normalize_host(value))
}
fn handle_login(client: &RpcClient, options: &Options) -> ExitCode {
    // Check daemon reachability before prompting for a secret. Login is an RPC
    // operation; a stopped daemon must not look like a credential problem.
    if let Err(error) = client.check_connection() {
        report_rpc_error(&error);
        return ExitCode::FAILURE;
    }
    let host = match &options.host {
        Some(host) => Some(normalize_host(host)),
        None => prompt_box_host(),
    };
    let user = match &options.user {
        Some(user) => user.clone(),
        None => {
            use std::io::{self, Write};
            print!("FRITZ!Box user: ");
            io::stdout().flush().ok();
            let mut user = String::new();
            match io::stdin().lock().read_line(&mut user) {
                Ok(_) => user.trim_end_matches(&['\n', '\r'][..]).to_string(),
                Err(error) => {
                    eprintln!("fbox-usb: {error}");
                    return ExitCode::FAILURE;
                }
            }
        }
    };
    if user.is_empty() {
        eprintln!("fbox-usb: a user name is required");
        return ExitCode::FAILURE;
    }
    let password = if options.password_stdin {
        let mut password = String::new();
        let read = std::io::stdin()
            .lock()
            .read_line(&mut password)
            .map_err(|error| format!("read password from stdin: {error}"));
        match read {
            Ok(0) => {
                eprintln!("fbox-usb: password stdin is empty");
                return ExitCode::FAILURE;
            }
            Ok(_) => {
                if password.ends_with('\n') {
                    password.pop();
                    if password.ends_with('\r') {
                        password.pop();
                    }
                }
                password
            }
            Err(error) => {
                eprintln!("fbox-usb: {error}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        match rpassword::prompt_password("FRITZ!Box password: ") {
            Ok(password) => password,
            Err(error) => {
                eprintln!("fbox-usb: {error}");
                return ExitCode::FAILURE;
            }
        }
    };
    if password.is_empty() {
        eprintln!("fbox-usb: a password is required");
        return ExitCode::FAILURE;
    }
    let params = serde_json::json!({
        "user": user,
        "password": password,
          "host": host,
        "save": options.save,
    });
    match client.call_params("login", params) {
        Ok(result) => print_value(&result),
        Err(error) => {
            report_rpc_error(&error);
            ExitCode::FAILURE
        }
    }
}

fn report_rpc_error(error: &RpcClientError) {
    eprintln!("fbox-usb: {error}");
    if error.is_daemon_unavailable() {
        eprintln!(
            "hint: start aura-usbd (`systemctl --user start aura-usbd.service`) \
             and ensure client and daemon use the same --socket path"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands_and_index() {
        let options = parse_args(&["up".to_string(), "--index".to_string(), "2".to_string()])
            .expect("options");
        assert_eq!(options.command, Command::Up);
        assert_eq!(options.index, Some(2));
    }

    #[test]
    fn list_does_not_send_index() {
        let options = parse_args(&["list".to_string()]).expect("options");
        assert_eq!(options.command, Command::List);
        assert_eq!(options.index, None);
    }

    #[test]
    fn login_defaults_to_saving() {
        let options = parse_args(&[
            "login".to_string(),
            "--user".to_string(),
            "alice".to_string(),
        ])
        .expect("options");
        assert_eq!(options.command, Command::Login);
        assert_eq!(options.user.as_deref(), Some("alice"));
        assert!(options.save);
    }

    #[test]
    fn no_save_flag_disables_persist() {
        let options = parse_args(&["login".to_string(), "--no-save".to_string()]).expect("options");
        assert_eq!(options.command, Command::Login);
        assert!(!options.save);
    }

    #[test]
    fn password_stdin_flag_is_parsed() {
        let options = parse_args(&[
            "login".to_string(),
            "--user".to_string(),
            "alice".to_string(),
            "--password-stdin".to_string(),
        ])
        .expect("options");
        assert_eq!(options.command, Command::Login);
        assert!(options.password_stdin);
    }

    #[test]
    fn rejects_unknown_command() {
        assert!(parse_args(&["bogus".to_string()]).is_err());
    }

    #[test]
    fn help_is_accepted_and_lists_commands() {
        let error = parse_args(&["--help".to_string()]).expect_err("help");
        assert!(error.contains("login"));
    }
}
