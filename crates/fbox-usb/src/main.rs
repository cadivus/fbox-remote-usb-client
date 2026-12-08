//! Command-line client for the control RPC.
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;

use aura_usbd::{default_socket_path, request_object};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    List,
    Up,
    Down,
    Status,
    Info,
    Recover,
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
            _ => None,
        }
    }

    fn method(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Up => "up",
            Self::Down => "down",
            Self::Status => "status",
            Self::Info => "info",
            Self::Recover => "recover",
        }
    }

    fn uses_index(self) -> bool {
        !matches!(self, Self::List | Self::Status)
    }
}

#[derive(Debug)]
struct Options {
    command: Command,
    index: Option<usize>,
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
        socket: socket.unwrap_or(default_socket_path().map_err(|error| error.to_string())?),
    })
}

fn usage() -> String {
    concat!(
        "usage: fbox-usb <list|up|down|status|info|recover> [--index N] [--socket PATH]\n",
        "commands:\n",
        "  list      list known USB devices\n",
        "  up        claim, export, and attach device\n",
        "  down      detach device while retaining AURA session\n",
        "  status    show daemon/device state\n",
        "  info      show device identity and attachment details\n",
        "  recover   recover leaked box claim and reattach device\n",
    )
    .to_string()
}

fn call(socket: &PathBuf, command: Command, index: Option<usize>) -> Result<Value, String> {
    let mut stream = UnixStream::connect(socket)
        .map_err(|error| format!("connect {}: {error}", socket.display()))?;
    let request = request_object(1, command.method(), index);
    let mut encoded = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
    encoded.push(b'\n');
    stream
        .write_all(&encoded)
        .map_err(|error| format!("write request: {error}"))?;
    stream
        .flush()
        .map_err(|error| format!("flush request: {error}"))?;

    let mut response = String::new();
    BufReader::new(stream)
        .read_line(&mut response)
        .map_err(|error| format!("read response: {error}"))?;
    let value: Value = serde_json::from_str(&response)
        .map_err(|error| format!("invalid JSON-RPC response: {error}"))?;
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown RPC error");
        return Err(message.to_string());
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| "JSON-RPC response has no result".to_string())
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
    match call(&options.socket, options.command, options.index) {
        Ok(result) => {
            match serde_json::to_string_pretty(&result) {
                Ok(encoded) => println!("{encoded}"),
                Err(error) => {
                    eprintln!("encode result: {error}");
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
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
    fn rejects_unknown_command() {
        assert!(parse_args(&["bogus".to_string()]).is_err());
    }

    #[test]
    fn help_is_accepted_and_lists_commands() {
        let error = parse_args(&["--help".to_string()]).expect_err("help");
        assert!(error.contains("recover"));
    }
}
