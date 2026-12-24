//! Runs the `docker` command, so that a person's own setup of it applies: contexts, sign-ins, proxies.

use std::io::{ErrorKind, Write};
use std::process::{Child, Command, Output, Stdio};

use anyhow::{Context as _, Result, anyhow, bail};

pub fn command<S: AsRef<std::ffi::OsStr>>(arguments: impl IntoIterator<Item = S>) -> Command {
    let mut command = Command::new("docker");
    // Docker's advertisements for its other products.
    command.env("DOCKER_CLI_HINTS", "false").args(arguments);
    command
}

/// Runs it until this process ends, however that ends, or until its input is closed. What it writes can be read.
pub fn follow<S: AsRef<std::ffi::OsStr>>(arguments: impl IntoIterator<Item = S>) -> Result<Child> {
    let docker = command(arguments);
    let mut shell = Command::new("/bin/sh");
    // The shell's input ends with this process. Its output is Docker's alone, and so ends with Docker.
    shell.args(["-c", r#""$@" & exec > /dev/null; read -r _; kill $! 2> /dev/null"#, "sh"]);
    shell.arg(docker.get_program()).args(docker.get_args());
    shell.envs(docker.get_envs().filter_map(|(name, value)| Some((name, value?))));
    shell.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("Couldn't run /bin/sh")
}

/// What it writes, without the line end.
pub fn run<S: AsRef<std::ffi::OsStr>>(arguments: impl IntoIterator<Item = S>) -> Result<String> {
    run_with_input(arguments, &[])
}

pub fn run_with_input<S: AsRef<std::ffi::OsStr>>(arguments: impl IntoIterator<Item = S>, input: &[u8]) -> Result<String> {
    let output = output(arguments, input)?;
    if !output.status.success() {
        bail!("Docker: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
}

/// Whether it succeeds, which for `inspect` is whether the thing exists.
pub fn succeeds<S: AsRef<std::ffi::OsStr>>(arguments: impl IntoIterator<Item = S>) -> Result<bool> {
    Ok(output(arguments, &[])?.status.success())
}

fn output<S: AsRef<std::ffi::OsStr>>(arguments: impl IntoIterator<Item = S>, input: &[u8]) -> Result<Output> {
    let mut child = command(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(not_started)?;
    let mut stdin = child.stdin.take().context("No input")?;
    std::thread::scope(|scope| {
        // Docker says on its own what is wrong if it stops reading.
        scope.spawn(move || stdin.write_all(input));
        Ok(child.wait_with_output()?)
    })
}

pub fn not_started(error: std::io::Error) -> anyhow::Error {
    if error.kind() == ErrorKind::NotFound {
        anyhow!("Docker isn't installed, which a container bay needs")
    } else {
        anyhow!("Couldn't run Docker: {error}")
    }
}
