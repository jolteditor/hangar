//! The agent that this build of Hangar puts into boxes.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use sha2::{Digest, Sha256};

pub struct Agent {
    pub program: Vec<u8>,
    /// Names what the program does: two builds with the same ID are the same.
    pub id: String,
}

impl Agent {
    /// The agent for boxes of this architecture, as Rust names it.
    pub fn find(architecture: &str) -> Result<Self> {
        let places = places(architecture)?;
        let Some(program) = places.iter().find_map(|path| fs::read(path).ok()) else {
            bail!(
                "Hangar's agent for {architecture} is missing: {}. In a build from source, make it with: \
                 cargo build -p hangar-agent --target {architecture}-unknown-linux-musl",
                places[0].display()
            );
        };
        let id = Sha256::digest(&program).iter().take(8).map(|byte| format!("{byte:02x}")).collect();
        Ok(Self { program, id })
    }

    /// Where it is in a running box. Several builds may be side by side.
    pub fn path(&self) -> String {
        format!("/run/hangar/agent-{}", self.id)
    }
}

/// Beside this program, or where Cargo builds it.
fn places(architecture: &str) -> Result<Vec<PathBuf>> {
    let program = std::env::current_exe()?.canonicalize()?;
    let folder = program.parent().context("This program is in no folder")?;
    let mut places = vec![folder.join(format!("hangar-agent-{architecture}"))];
    if let (Some(target), Some(profile)) = (folder.parent(), folder.file_name()) {
        places.push(target.join(format!("{architecture}-unknown-linux-musl")).join(profile).join("hangar-agent"));
    }
    Ok(places)
}
