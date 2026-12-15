use std::path::PathBuf;
use std::process::{Command, Stdio};

use vela_core::bridge::BRIDGE_WAKEUP_ARG;

use crate::error::BridgeError;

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
                let sibling = dir.join("Vela.exe");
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
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let installed = PathBuf::from(local).join("Vela").join("Vela.exe");
            if installed.is_file() {
                return Some(installed);
            }
        }
        None
    }
}

impl AppLauncher for WindowsAppLauncher {
    fn wakeup_or_launch(&self) -> Result<LaunchOutcome, BridgeError> {
        let exe = Self::locate_vela_exe().ok_or_else(|| {
            BridgeError::Launch("Vela.exe bulunamadı; lütfen masaüstü uygulamasını başlatın".into())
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
