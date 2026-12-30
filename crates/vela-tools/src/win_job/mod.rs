//! Platform process-tree containment for external tools (`yt-dlp`, `ffmpeg`, `ffprobe`).
//!
//! * Windows: a Win32 Job Object with `KILL_ON_JOB_CLOSE`.
//! * Unix: process groups created with `process_group(0)` and killed on drop.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{available_disk_space_bytes, ProcessJob, CREATE_NO_WINDOW};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{available_disk_space_bytes, ProcessJob};

#[cfg(not(any(windows, unix)))]
mod fallback;
#[cfg(not(any(windows, unix)))]
pub use fallback::{available_disk_space_bytes, ProcessJob};
