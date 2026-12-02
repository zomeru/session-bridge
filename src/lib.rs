#[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
compile_error!("Session Bridge supports macOS on Apple Silicon.");

pub mod codex_import;
pub mod index;
mod legacy;
pub mod model;
pub mod opencode;
pub mod opencode_import;
pub mod platform;
pub mod reader;
pub mod storage;
pub mod sync;
pub mod transfer;
