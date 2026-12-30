#[allow(unsafe_code)]
mod imp {
    use std::collections::HashSet;
    use std::ffi::CString;
    use std::mem::zeroed;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::Mutex;

    use tokio::process::Command;

    use crate::error::ToolError;

    /// Tracks child processes started for external tools so they can be terminated as
    /// process groups when the job is dropped.
    pub struct ProcessJob {
        pids: Mutex<HashSet<u32>>,
    }

    impl ProcessJob {
        pub fn new() -> Result<Self, ToolError> {
            Ok(Self {
                pids: Mutex::new(HashSet::new()),
            })
        }

        /// Places the child in its own process group so the whole tree can be signalled.
        pub fn configure_command(&self, cmd: &mut Command) {
            cmd.process_group(0);
        }

        pub fn assign_pid(&self, pid: u32) -> Result<(), ToolError> {
            let mut pids = self.lock_pids()?;
            pids.insert(pid);
            Ok(())
        }

        /// Stops tracking `pid` once the child has been reaped, preventing stale PID reuse.
        pub fn release_pid(&self, pid: u32) {
            if let Ok(mut pids) = self.pids.lock() {
                pids.remove(&pid);
            }
        }

        /// Kills the child's whole process group (used on cancellation/timeout paths).
        pub fn terminate_pid(&self, pid: u32) {
            kill_process_group(pid);
        }

        #[cfg(test)]
        pub(crate) fn is_tracking_pid(&self, pid: u32) -> bool {
            self.pids
                .lock()
                .map(|pids| pids.contains(&pid))
                .unwrap_or(false)
        }

        fn lock_pids(&self) -> Result<std::sync::MutexGuard<'_, HashSet<u32>>, ToolError> {
            self.pids.lock().map_err(|_| {
                ToolError::ProcessFailed("process job tracking lock poisoned".to_string())
            })
        }
    }

    impl Drop for ProcessJob {
        fn drop(&mut self) {
            if let Ok(pids) = self.pids.lock() {
                for &pid in pids.iter() {
                    kill_process_group(pid);
                }
            }
        }
    }

    fn kill_process_group(pid: u32) {
        let Ok(raw) = i32::try_from(pid) else {
            return;
        };
        // PIDs 0 and 1 would address the caller's own group or every process; never signal those.
        if raw <= 1 {
            return;
        }
        // SAFETY: `kill` with a negative pid signals only the process group created for this child
        // by `configure_command` (`process_group(0)`). Errors such as ESRCH (already exited) are
        // expected and intentionally ignored.
        unsafe {
            libc::kill(-raw, libc::SIGKILL);
        }
    }

    pub fn available_disk_space_bytes(path: &Path) -> Result<u64, ToolError> {
        let probe = path
            .ancestors()
            .find(|p| !p.as_os_str().is_empty() && p.exists())
            .ok_or_else(|| {
                ToolError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("no existing ancestor directory for {}", path.display()),
                ))
            })?;

        let probe_c = CString::new(probe.as_os_str().as_bytes()).map_err(|_| {
            ToolError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("path contains NUL byte: {}", probe.display()),
            ))
        })?;

        // SAFETY: `statvfs` is a plain C struct that is valid when zero-filled.
        let mut stat: libc::statvfs = unsafe { zeroed() };
        // SAFETY: `probe_c` is a valid NUL-terminated path and `stat` is a writable struct.
        let rc = unsafe { libc::statvfs(probe_c.as_ptr(), &raw mut stat) };
        if rc != 0 {
            return Err(ToolError::Io(std::io::Error::last_os_error()));
        }
        let block_size = if stat.f_frsize > 0 {
            stat.f_frsize as u64
        } else {
            stat.f_bsize as u64
        };
        Ok(block_size.saturating_mul(stat.f_bavail as u64))
    }
}

pub use imp::{available_disk_space_bytes, ProcessJob};
