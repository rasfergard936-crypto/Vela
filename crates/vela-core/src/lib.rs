#![forbid(unsafe_code)]

pub mod error;
pub mod manifest;
pub mod progress;
pub mod state;
pub mod url;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
}
