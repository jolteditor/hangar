//! Runs one virtual machine, which is this process: `hangar-krun FOLDER`, with the files that
//! [`hangar_bay::machine`] tells of. It ends when the machine does.
//!
//! A program of its own, as macOS lets only one that is signed for it use the hypervisor.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod control;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod machine;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod network;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> std::process::ExitCode {
    let Err(error) = machine::run();
    eprintln!("{error:#}");
    std::process::ExitCode::FAILURE
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {
    eprintln!("hangar-krun needs Linux or macOS");
}
