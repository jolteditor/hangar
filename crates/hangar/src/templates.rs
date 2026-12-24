//! What bays can be made from.

use anyhow::Result;
use clap::Subcommand;

use crate::bays::print_table;
use crate::location::Location;

#[derive(Subcommand)]
pub enum Command {
    /// List the templates that have names. Bays can also be made from images, unless the server's administrator doesn't want that
    List {
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
    },
}

pub fn run(command: Command, location: &Location) -> Result<()> {
    let Command::List { json } = command;
    let templates = location.templates()?;
    if json {
        println!("{}", serde_json::to_string(&templates)?);
        return Ok(());
    }
    let row = |template: &hangar_types::Template| [template.name.clone(), template.image.clone().unwrap_or_else(|| "Hangar's own".into())];
    print_table(["NAME", "IMAGE"], templates.iter().map(row).collect());
    Ok(())
}
