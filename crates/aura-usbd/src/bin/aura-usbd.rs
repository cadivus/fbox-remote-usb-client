//! The aura-usbd daemon entrypoint.
use std::path::PathBuf;
use std::sync::Arc;

use aura_usbd::{default_socket_path, LiveConfig, LiveService, RpcServer};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

fn main() -> std::process::ExitCode {
    let mut socket_path = match default_socket_path() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("aura-usbd: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut position = 0;
    while position < args.len() {
        match args[position].as_str() {
            "--socket" => {
                position += 1;
                let Some(value) = args.get(position) else {
                    eprintln!("aura-usbd: --socket needs value");
                    return std::process::ExitCode::from(2);
                };
                socket_path = PathBuf::from(value);
            }
            option => {
                eprintln!("aura-usbd: unknown option {option:?}");
                return std::process::ExitCode::from(2);
            }
        }
        position += 1;
    }

    let config = match LiveConfig::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("aura-usbd: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let service = Arc::new(LiveService::new(config));
    service.set_self_ref(Arc::downgrade(&service));
    let service: Arc<dyn aura_usbd::DeviceService> = service.clone();
    let server = match RpcServer::bind(&socket_path, service) {
        Ok(server) => server,
        Err(error) => {
            eprintln!("aura-usbd: bind {}: {error}", socket_path.display());
            return std::process::ExitCode::FAILURE;
        }
    };
    println!("ready {}", socket_path.display());
    install_shutdown_handler(server.shutdown_handle());
    match server.run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("aura-usbd: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Stop RPC loop on SIGTERM/SIGINT so `RpcServer::drop` removes stale socket.
fn install_shutdown_handler(shutdown: aura_usbd::ShutdownHandle) {
    std::thread::spawn(move || {
        let mut signals = match Signals::new([SIGTERM, SIGINT]) {
            Ok(signals) => signals,
            Err(error) => {
                eprintln!("aura-usbd: install signal handler: {error}");
                return;
            }
        };
        // Block on the first signal, then ask the loop to stop once.
        if let Some(_signal) = signals.forever().next() {
            shutdown.shutdown();
        }
    });
}
