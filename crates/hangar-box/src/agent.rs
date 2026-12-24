//! The parts of Hangar beside the command. One is the agent that it puts into boxes.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use crate::short_hash;

pub struct Agent {
    pub program: Vec<u8>,
    /// Names what the program does: two builds with the same ID are the same.
    pub id: String,
}

impl Agent {
    /// The agent for boxes of this architecture, as Rust names it.
    pub fn find(architecture: &str) -> Result<Self> {
        let path = find(
            &format!("hangar-agent-{architecture}"),
            |target, profile| target.join(format!("{architecture}-unknown-linux-musl")).join(profile).join("hangar-agent"),
            &format!("cargo build -p hangar-agent --target {architecture}-unknown-linux-musl"),
        )?;
        let program = fs::read(&path).with_context(|| format!("Couldn't read {}", path.display()))?;
        let id = short_hash(&program);
        Ok(Self { program, id })
    }

    /// Where it is in a running box. Several builds may be side by side.
    pub fn path(&self) -> String {
        format!("/run/hangar/agent-{}", self.id)
    }
}

/// A part of Hangar that is a file of its own: beside this program, or where it is built, which `built` says for Cargo's
/// target folder and profile.
pub fn find(name: &str, built: impl FnOnce(&Path, &Path) -> PathBuf, how_to_build: &str) -> Result<PathBuf> {
    let program = std::env::current_exe()?.canonicalize()?;
    let folder = program.parent().context("This program is in no folder")?;
    let beside = folder.join(name);
    if beside.exists() {
        return Ok(beside);
    }
    if let (Some(target), Some(profile)) = (folder.parent(), folder.file_name()) {
        let built = built(target, Path::new(profile));
        if built.exists() {
            return Ok(built);
        }
    }
    bail!("A part of Hangar is missing: {}. In a build from source, make it with: {how_to_build}", beside.display())
}
