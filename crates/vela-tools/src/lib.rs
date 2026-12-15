#![deny(unsafe_code)]

pub mod error;
pub mod installer;
pub mod muxer;
pub mod paths;
pub mod verifier;
pub mod win_job;
pub mod ytdlp;
pub mod ytdlp_fallback;
pub mod ytdlp_update;

pub use error::ToolError;
