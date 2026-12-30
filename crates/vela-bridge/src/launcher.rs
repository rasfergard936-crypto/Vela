use std::path::PathBuf;
use std::process::{Command, Stdio};

use vela_core::bridge::BRIDGE_WAKEUP_ARG;
use vela_core::platform::{resolve_vela_data_dir, VELA_APP_EXE_NAME};

use crate::error::BridgeError;
#[cfg(unix)]
use crate::registry::is_executable_file;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchOutcome {
    Signaled,
}

pub trait AppLauncher {
    fn wakeup_or_launch(&self) -> Result<LaunchOutcome, BridgeError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsAppLauncher;

impl WindowsAppLauncher {
    pub fn locate_vela_exe() -> Option<PathBuf> {
        if let Ok(current) = std::env::current_exe() {
            if let Some(dir) = current.parent() {
                let sibling = dir.join(VELA_APP_EXE_NAME);
                if sibling.is_file() {
                    return Some(sibling);
                }
            }
        }
        if let Some(override_exe) = std::env::var_os("VELA_APP_EXE") {
            let p = PathBuf::from(override_exe);
            if p.is_file() {
                return Some(p);
            }
        }
        let local_appdata = std::env::var_os("LOCALAPPDATA");
        let xdg_data_home = std::env::var_os("XDG_DATA_HOME");
        let home = std::env::var_os("HOME");
        if let Some(data_dir) = resolve_vela_data_dir(
            local_appdata.as_deref(),
            xdg_data_home.as_deref(),
            home.as_deref(),
        ) {
            let installed = data_dir.join(VELA_APP_EXE_NAME);
            if installed.is_file() {
                return Some(installed);
            }
        }
        #[cfg(unix)]
        {
            find_in_path(VELA_APP_EXE_NAME)
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

#[cfg(unix)]
fn find_in_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(binary_name))
        .find(|candidate| is_executable_file(candidate))
}

impl AppLauncher for WindowsAppLauncher {
    fn wakeup_or_launch(&self) -> Result<LaunchOutcome, BridgeError> {
        let exe = Self::locate_vela_exe().ok_or_else(|| {
            BridgeError::Launch(format!(
                "{VELA_APP_EXE_NAME} bulunamadı; lütfen masaüstü uygulamasını başlatın"
            ))
        })?;

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
            const DETACHED_PROCESS: u32 = 0x0000_0008;

            let spawn_with_flags = |flags: u32| {
                let mut cmd = Command::new(&exe);
                cmd.arg(BRIDGE_WAKEUP_ARG)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(flags);
                cmd.spawn()
            };

            let child = spawn_with_flags(
                CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB,
            )
            .or_else(|_| spawn_with_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS));

            child.map_err(|e| BridgeError::Launch(e.to_string()))?;
            Ok(LaunchOutcome::Signaled)
        }

        #[cfg(not(windows))]
        {
            let mut cmd = Command::new(&exe);
            cmd.arg(BRIDGE_WAKEUP_ARG)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd.spawn()
                .map_err(|e| BridgeError::Launch(e.to_string()))?;
            Ok(LaunchOutcome::Signaled)
        }
    }
}
