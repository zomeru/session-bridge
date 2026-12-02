#[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
compile_error!("Session Bridge supports macOS on Apple Silicon.");

pub mod index;
pub mod model;
pub mod opencode;
pub mod platform;
pub mod reader;
pub mod storage;
pub mod sync;
pub mod transfer;
