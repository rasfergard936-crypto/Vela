#[allow(unsafe_code)]
mod imp {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, BorrowedHandle};
    use std::os::windows::process::CommandExt;
    use std::path::Path;

    use tokio::process::Command;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    use crate::error::ToolError;

    pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub struct ProcessJob {
        handle: HANDLE,
    }

    // SAFETY: A Win32 Job Object kernel HANDLE is process-global and thread-safe for
    // `AssignProcessToJobObject`; `ProcessJob` owns the single handle and closes it on `Drop`.
    unsafe impl Send for ProcessJob {}
    // SAFETY: `AssignProcessToJobObject` on a valid Job Object handle is synchronized by the Windows kernel.
    unsafe impl Sync for ProcessJob {}

    impl ProcessJob {
        pub fn new() -> Result<Self, ToolError> {
            // SAFETY: Passing null security attributes and unnamed job object is valid Win32 API usage.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                // SAFETY: `GetLastError` reads the calling thread's Win32 error code.
                let code = unsafe { GetLastError() };
                return Err(ToolError::Win32(format!(
                    "CreateJobObjectW failed with error {code}"
                )));
            }

            // SAFETY: Zeroed `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is a valid C POD struct.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;

            let info_ptr: *const c_void = (&raw const info).cast::<c_void>();
            let info_len = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                .unwrap_or(u32::MAX);

            // SAFETY: `handle` is a valid Job Object handle and `info_ptr` points to `info_len` initialized bytes.
            let ok = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    info_ptr,
                    info_len,
                )
            };
            if ok == 0 {
                // SAFETY: `GetLastError` and `CloseHandle` are called on failure cleanup for the owned handle.
                let code = unsafe { GetLastError() };
                // SAFETY: `handle` is open and uniquely owned here.
                unsafe {
                    CloseHandle(handle);
                }
                return Err(ToolError::Win32(format!(
                    "SetInformationJobObject failed with error {code}"
                )));
            }

            Ok(Self { handle })
        }

        /// Applies platform spawn flags so the child never flashes a console window.
        pub fn configure_command(&self, cmd: &mut Command) {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        pub fn assign_handle(&self, process_handle: BorrowedHandle<'_>) -> Result<(), ToolError> {
            self.assign_raw_handle_inner(process_handle.as_raw_handle() as HANDLE)
        }

        fn assign_raw_handle_inner(&self, proc_handle: HANDLE) -> Result<(), ToolError> {
            // SAFETY: `self.handle` is a valid Job Object and callers pass a live process handle.
            let ok = unsafe { AssignProcessToJobObject(self.handle, proc_handle) };
            if ok == 0 {
                // SAFETY: `GetLastError` reads the last Win32 error on this thread.
                let code = unsafe { GetLastError() };
                return Err(ToolError::Win32(format!(
                    "AssignProcessToJobObject failed with error {code}"
                )));
            }
            Ok(())
        }

        pub fn assign_pid(&self, pid: u32) -> Result<(), ToolError> {
            // SAFETY: `OpenProcess` opens a process handle for `pid` with quota/terminate rights required by job assignment.
            let proc_handle = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
            if proc_handle.is_null() {
                // SAFETY: `GetLastError` reads the last Win32 error on this thread.
                let code = unsafe { GetLastError() };
                return Err(ToolError::Win32(format!(
                    "OpenProcess({pid}) failed with error {code}"
                )));
            }
            let res = self.assign_raw_handle_inner(proc_handle);
            // SAFETY: `proc_handle` was opened above and is closed immediately after assignment.
            unsafe {
                CloseHandle(proc_handle);
            }
            res
        }

        /// Windows keeps descendants inside the Job Object; nothing extra is required on release.
        pub fn release_pid(&self, _pid: u32) {}

        /// Windows terminates the direct child through `Child::kill`; its descendants stay in the Job Object.
        pub fn terminate_pid(&self, _pid: u32) {}

        #[cfg(test)]
        pub(crate) fn is_tracking_pid(&self, _pid: u32) -> bool {
            false
        }
    }

    impl Drop for ProcessJob {
        fn drop(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                // SAFETY: `self.handle` is uniquely owned by `ProcessJob` and closed once on drop.
                unsafe {
                    CloseHandle(self.handle);
                }
            }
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

        let wide: Vec<u16> = probe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_available: u64 = 0;

        // SAFETY: `wide` is null-terminated UTF-16 and `free_available` is a valid mutable `u64`.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &raw mut free_available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            // SAFETY: `GetLastError` reads the calling thread's Win32 error code.
            let code = unsafe { GetLastError() };
            return Err(ToolError::Win32(format!(
                "GetDiskFreeSpaceExW({}) failed with error {code}",
                probe.display()
            )));
        }
        Ok(free_available)
    }
}

pub use imp::{available_disk_space_bytes, ProcessJob, CREATE_NO_WINDOW};
