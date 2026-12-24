//! The parts of Hangar beside the command. One is the agent that it puts into bays.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context as _, Result, bail};

use crate::short_hash;

pub struct Agent {
    pub file: PathBuf,
    pub program: Vec<u8>,
    /// Names what the program does: two builds with the same ID are the same.
    pub id: String,
}

impl Agent {
    /// The agent for bays of this architecture, as Rust names it.
    pub fn find(architecture: &str) -> Result<Self> {
        let path = find(
            &format!("hangar-agent-{architecture}"),
            |target, profile| target.join(format!("{architecture}-unknown-linux-musl")).join(profile).join("hangar-agent"),
            &format!("cargo build -p hangar-agent --target {architecture}-unknown-linux-musl"),
        )?;
        let program = fs::read(&path).with_context(|| format!("Couldn't read {}", path.display()))?;
        let id = short_hash(&program);
        Ok(Self { file: path, program, id })
    }

    /// Where it is in a running bay. Several builds may be side by side.
    pub fn path(&self) -> String {
        format!("/run/hangar/agent-{}", self.id)
    }
}

/// This program's file. It stays the same when there is a new one in its place, if this was called before.
pub fn program() -> Result<&'static Path> {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    if let Some(program) = PROGRAM.get() {
        return Ok(program);
    }
    let program = std::env::current_exe()?.canonicalize()?;
    Ok(PROGRAM.get_or_init(|| program))
}

/// A part of Hangar that is a file of its own: beside this program, or where it is built, which `built` says for Cargo's
/// target folder and profile.
pub fn find(name: &str, built: impl FnOnce(&Path, &Path) -> PathBuf, how_to_build: &str) -> Result<PathBuf> {
    let folder = program()?.parent().context("This program is in no folder")?;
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
