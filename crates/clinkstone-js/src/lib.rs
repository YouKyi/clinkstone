//! Runs a script written by a website, in one process per computation.
//! Call `run_if_child` before creating the runtime or reading the configuration.
#[cfg(all(target_os = "linux", not(target_arch = "arm")))]
mod engine;
#[cfg(all(target_os = "linux", not(target_arch = "arm")))]
mod jail;
#[cfg(all(target_os = "linux", not(target_arch = "arm")))]
mod process;
#[cfg(all(target_os = "linux", not(target_arch = "arm")))]
pub use process::{compute, evaluate, run_if_child};

/// Whether this platform has the engine and its isolation. Otherwise nothing is ever executed.
pub const AVAILABLE: bool = cfg!(all(target_os = "linux", not(target_arch = "arm")));

#[cfg(not(all(target_os = "linux", not(target_arch = "arm"))))]
mod absent {
    pub async fn evaluate(_: &str, _: &str) -> std::io::Result<String> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    pub fn compute(_: &str, _: String) -> Option<String> {
        None
    }
    pub fn run_if_child() {}
}
#[cfg(not(all(target_os = "linux", not(target_arch = "arm"))))]
pub use absent::{compute, evaluate, run_if_child};
