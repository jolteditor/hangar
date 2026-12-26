//! Suspends the machine when the `hangar` command asks for it.

use std::fs::{self, File};
use std::io::{BufRead as _, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;

use anyhow::{Context as _, Result, bail};
use hangar_bay::machine::{PROGRAM, SUSPEND, SUSPENDED, SUSPENDING, delete};
use krun::VmmHandle;

/// Serves requests, in the background. The disks are those of the machine.
pub fn serve(listener: UnixListener, handle: VmmHandle, disks: Vec<PathBuf>) {
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if let Err(error) = answer(&stream, &handle, &disks) {
                log::error!("{error:#}");
                let _ = write!(&stream, "{error:#}");
            }
        }
    });
}

/// Doesn't return if the machine is suspended.
fn answer(stream: &UnixStream, handle: &VmmHandle, disks: &[PathBuf]) -> Result<()> {
    let mut request = String::new();
    BufReader::new(stream).read_line(&mut request)?;
    if request.trim_end() != SUSPEND {
        bail!("The machine doesn't know how to {request}");
    }
    if let Err(error) = suspend(handle, disks) {
        // Nothing has changed for the machine but the time.
        handle.resume()?;
        let _ = delete(Path::new(SUSPENDING));
        return Err(error);
    }
    std::process::exit(0)
}

fn suspend(handle: &VmmHandle, disks: &[PathBuf]) -> Result<()> {
    keep_program().context("Couldn't keep the program that the machine runs on")?;
    delete(Path::new(SUSPENDING))?;
    handle.snapshot(Path::new(SUSPENDING))?;
    // If the power fails, either all of it is there or the bay is one that was running. The disks have to be as the memory knows them.
    for file in fs::read_dir(SUSPENDING)? {
        File::open(file?.path())?.sync_all()?;
    }
    for disk in disks {
        File::open(disk)?.sync_all()?;
    }
    File::open(SUSPENDING)?.sync_all()?;
    fs::rename(SUSPENDING, SUSPENDED)?;
    // The machine can't go on any more. If this fails and the power does too, the bay is one that was running.
    let _ = File::open(".").and_then(|folder| folder.sync_all());
    Ok(())
}

/// Copies this program to where the machine goes on with it, unless it is that already.
fn keep_program() -> Result<()> {
    // On Linux this leads to the program even if it was deleted.
    let own = if cfg!(target_os = "linux") { "/proc/self/exe".into() } else { std::env::current_exe()? };
    if own.canonicalize().ok().is_some_and(|own| fs::canonicalize(PROGRAM).is_ok_and(|kept| kept == own)) {
        return Ok(());
    }
    let new = format!("{PROGRAM}.new");
    fs::copy(own, &new)?;
    Ok(fs::rename(new, PROGRAM)?)
}
