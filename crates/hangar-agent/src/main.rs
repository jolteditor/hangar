//! Hangar's part inside a bay. Linux only.
//!
//! - `boot` is a container bay's first process, and `init` a virtual machine's. They start the bay's system.
//! - `contain` makes the container itself, in a pod.
//! - `connect` gives a connection to a VM bay, or one in a pod, to the agent that it wants. `clock` keeps a VM's time, and `space`
//!   the space that it takes.
//! - `serve` serves one connection of the `hangar` command, over its standard streams. Nothing of the
//!   agent keeps running between connections, so there is nothing to update in a running bay.
//! - `hold` holds a terminal, so that it outlives connections.
//! - `environment` holds an environment, and `docker` runs its Docker.
//! - `images` keeps Docker's images, for all environments.
//! - `enter` turns into the program to run, as the person's user, or copies files.

#[cfg(target_os = "linux")]
mod boot;
#[cfg(target_os = "linux")]
mod contain;
#[cfg(target_os = "linux")]
mod enter;
#[cfg(target_os = "linux")]
mod environment;
#[cfg(target_os = "linux")]
mod files;
#[cfg(target_os = "linux")]
mod images;
#[cfg(target_os = "linux")]
mod install;
#[cfg(target_os = "linux")]
mod machine;
#[cfg(target_os = "linux")]
mod program;
#[cfg(target_os = "linux")]
mod serve;
#[cfg(target_os = "linux")]
mod shared;
#[cfg(target_os = "linux")]
mod space;
#[cfg(target_os = "linux")]
mod terminal;
#[cfg(target_os = "linux")]
mod usage;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use anyhow::{Context as _, Result, bail};
    use std::process::ExitCode;

    fn argument<T: serde::de::DeserializeOwned>(text: Option<&String>) -> Result<T> {
        serde_json::from_str(text.context("An argument is missing")?).context("The argument can't be read")
    }

    // Docker starts programs without one, which would let everyone write to every new file.
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o022));
    if std::process::id() == 1 && std::env::args().next().as_deref() == Some(machine::INIT) {
        machine::run();
    }
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let run = || -> Result<ExitCode> {
        match arguments.first().map(String::as_str) {
            Some("boot") => match boot::boot_container(&argument(arguments.get(1))?)? {},
            Some("contain") => contain::run(&argument(arguments.get(1))?),
            Some("connect") => match machine::connect()? {},
            Some("clock") => match machine::keep_time()? {},
            Some("space") => match space::keep(argument(arguments.get(1))?)? {},
            Some("serve") => serve::serve().map(|()| ExitCode::SUCCESS),
            Some("hold") => terminal::hold(argument(arguments.get(1))?).map(|()| ExitCode::SUCCESS),
            Some("environment") => environment::hold(&argument(arguments.get(1))?).map(|()| ExitCode::SUCCESS),
            Some("docker") => environment::serve_docker(arguments.get(1).context("An argument is missing")?).map(|()| ExitCode::SUCCESS),
            Some("images") => images::serve().map(|()| ExitCode::SUCCESS),
            Some("enter") => match enter::enter(&argument(arguments.get(1))?)? {},
            _ => bail!("hangar-agent is started by the hangar command"),
        }
    };
    run().unwrap_or_else(|error| {
        eprintln!("hangar: {error:#}");
        // What a shell exits with when it can't start a program.
        ExitCode::from(126)
    })
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("hangar-agent runs in a bay, on Linux");
}
