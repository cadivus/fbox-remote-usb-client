//! Command-line client for the control RPC.
use std::path::PathBuf;
use std::process::ExitCode;

use aura_usbd::{default_socket_path, RpcClient};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    List,
    Up,
    Down,
    Status,
    Info,
    Recover,
    Login,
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
    save: bool,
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
    let mut save = true;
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
            "--no-save" => save = false,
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
        save,
        socket: socket.unwrap_or(default_socket_path().map_err(|error| error.to_string())?),
    })
}

fn usage() -> String {
    concat!(
        "usage: fbox-usb <list|up|down|status|info|recover|login|logout|auth>\n",
        "          [--index N] [--socket PATH] [--user U] [--no-save]\n",
        "commands:\n",
        "  list      list known USB devices\n",
        "  up        claim, export, and attach device\n",
        "  down      detach device while retaining the AURA session\n",
        "  status    show daemon, device, and auth state\n",
        "  info      show device identity and attachment details\n",
        "  recover   recover a leaked box claim and reattach device\n",
        "  login     store or refresh the box credential (password prompted)\n",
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
            eprintln!("fbox-usb: {error}");
            ExitCode::FAILURE
        }
    }
}

fn handle_login(client: &RpcClient, options: &Options) -> ExitCode {
    let user = match &options.user {
        Some(user) => user.clone(),
        None => match rpassword::prompt_password("FRITZ!Box user: ") {
            Ok(user) => user,
            Err(error) => {
                eprintln!("fbox-usb: {error}");
                return ExitCode::FAILURE;
            }
        },
    };
    if user.is_empty() {
        eprintln!("fbox-usb: a user name is required");
        return ExitCode::FAILURE;
    }
    let password = match rpassword::prompt_password("FRITZ!Box password: ") {
        Ok(password) => password,
        Err(error) => {
            eprintln!("fbox-usb: {error}");
            return ExitCode::FAILURE;
        }
    };
    let params = serde_json::json!({
        "user": user,
        "password": password,
        "save": options.save,
    });
    match client.call_params("login", params) {
        Ok(result) => print_value(&result),
        Err(error) => {
            eprintln!("fbox-usb: {error}");
            ExitCode::FAILURE
        }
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
    fn rejects_unknown_command() {
        assert!(parse_args(&["bogus".to_string()]).is_err());
    }

    #[test]
    fn help_is_accepted_and_lists_commands() {
        let error = parse_args(&["--help".to_string()]).expect_err("help");
        assert!(error.contains("login"));
    }
}
