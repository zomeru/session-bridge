#[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
compile_error!("Session Bridge supports macOS on Apple Silicon.");

pub mod model;
pub mod opencode;
pub mod reader;
