#![forbid(unsafe_code)]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use vela_bridge::handler::{run_message_loop, BridgeHandler};
use vela_bridge::launcher::WindowsAppLauncher;
use vela_bridge::registry::{
    query_registration_status, register_native_host, unregister_native_host,
};
use vela_core::bridge::ChromeExtensionId;
use vela_store::Store;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(vela_data_dir) = resolve_vela_data_dir() else {
        eprintln!(
            "Vela data directory could not be resolved (set LOCALAPPDATA on Windows, or XDG_DATA_HOME/HOME on Unix)"
        );
        std::process::exit(1);
    };

    if let Some(exit_code) = try_handle_cli_command(&args, &vela_data_dir) {
        std::process::exit(exit_code);
    }

    let db_path = vela_data_dir.join("vela.db");
    let store = match Store::open(&db_path) {
        Ok(s) => Arc::new(s),
        Err(err) => {
            eprintln!("vela-bridge failed to open database: {err}");
            std::process::exit(1);
        }
    };

    let handler = BridgeHandler::new(store, WindowsAppLauncher, env!("CARGO_PKG_VERSION"));
    let stdin = io::stdin();
    let stdout = io::stdout();
    if let Err(err) = run_message_loop(stdin.lock(), stdout.lock(), &handler) {
        eprintln!("vela-bridge framing error: {err}");
        std::process::exit(1);
    }
}

fn try_handle_cli_command(args: &[String], vela_data_dir: &Path) -> Option<i32> {
    let first = args.first()?.as_str();
    match first {
        "--register" => {
            let Some(raw_id) = args.get(1) else {
                eprintln!("Usage: vela-bridge --register <32-char-extension-id>");
                return Some(2);
            };
            let ext_id = match ChromeExtensionId::parse(raw_id) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("{err}");
                    return Some(2);
                }
            };
            let exe = match std::env::current_exe() {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("current_exe failed: {err}");
                    return Some(1);
                }
            };
            match register_native_host(vela_data_dir, &exe, &ext_id) {
                Ok(status) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&status).unwrap_or_default()
                    );
                    Some(0)
                }
                Err(err) => {
                    eprintln!("register failed: {err}");
                    Some(1)
                }
            }
        }
        "--unregister" => match unregister_native_host(vela_data_dir) {
            Ok(status) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&status).unwrap_or_default()
                );
                Some(0)
            }
            Err(err) => {
                eprintln!("unregister failed: {err}");
                Some(1)
            }
        },
        "--status" => match query_registration_status(vela_data_dir) {
            Ok(status) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&status).unwrap_or_default()
                );
                Some(0)
            }
            Err(err) => {
                eprintln!("status query failed: {err}");
                Some(1)
            }
        },
        // Chrome passes chrome-extension://<id>/ and --parent-window=... on stdio launch.
        _ => None,
    }
}

fn resolve_vela_data_dir() -> Option<PathBuf> {
    let local_appdata = std::env::var_os("LOCALAPPDATA");
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    vela_core::platform::resolve_vela_data_dir(
        local_appdata.as_deref(),
        xdg_data_home.as_deref(),
        home.as_deref(),
    )
}
