use std::path::Path;

use tokio::process::Command;

use crate::error::ToolError;

pub struct ProcessJob;

impl ProcessJob {
    pub fn new() -> Result<Self, ToolError> {
        Ok(Self)
    }

    pub fn configure_command(&self, _cmd: &mut Command) {}

    pub fn assign_pid(&self, _pid: u32) -> Result<(), ToolError> {
        Ok(())
    }

    pub fn release_pid(&self, _pid: u32) {}

    pub fn terminate_pid(&self, _pid: u32) {}
}

pub fn available_disk_space_bytes(_path: &Path) -> Result<u64, ToolError> {
    Err(ToolError::ProcessFailed(
        "disk space probing is not supported on this platform".to_string(),
    ))
}
