//! Copies files out of an environment or into it, as an archive in this process's output or input.

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter};
use std::os::fd::AsFd;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use hangar_files::{Found, Target};
use hangar_proto::Files;
use nix::sys::signal::{SigHandler, Signal, signal};

/// What is read or written at once.
const PIECE: usize = 256 << 10;

/// Whether all was copied. If not, it was told what is missing.
pub fn copy(files: &Files, resolve: impl Fn(&str) -> PathBuf) -> Result<bool> {
    match files {
        Files::Out { paths, folders } => {
            let found = Found::new(paths.iter().map(|path| resolve(path)).collect(), *folders)?;
            // Not `Stdout`, which looks for line ends in what it is given.
            let output = File::from(io::stdout().as_fd().try_clone_to_owned()?);
            found.write(BufWriter::with_capacity(PIECE, output), |text| eprintln!("hangar: {text}"))
        }
        Files::In { to } => {
            // When the connection is lost, the input ends too. Then there is time to delete what of a file has arrived.
            // SAFETY: no handler is set.
            unsafe { signal(Signal::SIGTERM, SigHandler::SigIgn)? };
            let mut input = BufReader::with_capacity(PIECE, io::stdin().lock());
            let mut names = String::new();
            input.read_line(&mut names)?;
            let names: Vec<Option<String>> = serde_json::from_str(&names).context("Couldn't read what the copies are called")?;
            let names = names.into_iter().map(|name| name.map(Into::into)).collect();
            Target::new(resolve(to), names)?.read(input).map(|()| true)
        }
    }
}
