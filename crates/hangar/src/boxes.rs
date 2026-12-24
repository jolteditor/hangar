//! The commands for boxes: `hangar box`.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::{Subcommand, ValueEnum};
use hangar_box::{Boxes, Connection, Settings, Size, Status, Type};
use hangar_proto::{Reply, Request, Run, TerminalInfo};
use serde::Serialize;

use crate::environments::memory;
use crate::session;

#[derive(Subcommand)]
pub enum Command {
    /// Make a box and start it
    Create {
        name: String,
        /// What to make it from: `ubuntu`, `rocky`, or an OCI image with systemd
        #[arg(long, default_value = "ubuntu", value_name = "TEMPLATE")]
        from: String,
        /// What it is, which can't be changed later
        #[arg(long = "type", value_enum)]
        box_type: BoxType,
        /// The most memory that a VM takes, as in `8G`. Half of this computer's if left out
        #[arg(long, value_parser = memory)]
        memory: Option<u64>,
        /// How many processors a VM has. As many as this computer if left out
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=64))]
        cpus: Option<u8>,
    },
    /// List the boxes
    List {
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
    },
    /// Start a box. Other commands do so too, when they need it
    Start { name: String },
    /// Stop a box and all that runs in it
    Stop { name: String },
    /// Delete a box and all files in it, its home included
    Remove {
        name: String,
        /// Don't ask
        #[arg(long)]
        yes: bool,
    },
    /// Run a program in a box, outside its environments
    Run {
        /// The box, which may be left out if there is only one
        name: Option<String>,
        /// The folder to run it in, rather than the home
        #[arg(long)]
        dir: Option<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Open a terminal in a box. It stays when the connection ends
    Shell {
        /// The box, which may be left out if there is only one
        name: Option<String>,
        /// The terminal to go back to, or a name for a new one
        #[arg(long)]
        terminal: Option<String>,
        /// The folder a new terminal starts in, rather than the home
        #[arg(long)]
        dir: Option<String>,
    },
    /// List a box's terminals
    Terminals {
        /// The box, which may be left out if there is only one
        name: Option<String>,
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
    },
    /// Close a box's terminal and the shell in it
    Close { name: String, terminal: String },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum BoxType {
    /// A virtual machine, which keeps what runs in it away from this computer
    Vm,
    /// A privileged Docker container, which is lighter and prevents only accidents
    Container,
}

/// A box as programs read it. The format is stable.
#[derive(Serialize)]
struct Listed {
    name: String,
    #[serde(rename = "type")]
    box_type: Type,
    template: String,
    status: Status,
    created: u64,
}

pub fn run(command: Command) -> Result<ExitCode> {
    let boxes = Boxes::open()?;
    match command {
        Command::Create { name, from, box_type, memory, cpus } => {
            let box_type = match box_type {
                BoxType::Vm => Type::Vm,
                BoxType::Container if memory.is_some() || cpus.is_some() => bail!("Only a VM has a size. A container uses what there is"),
                BoxType::Container => Type::Container,
            };
            boxes.create(&name, box_type, &from, Size { memory, processors: cpus }, &mut progress)?;
        }
        Command::List { json } => list(boxes.list()?, json)?,
        Command::Start { name } => boxes.start(&name, &mut progress)?,
        Command::Stop { name } => boxes.stop(&name)?,
        Command::Remove { name, yes } => {
            let name = boxes.find(Some(&name))?;
            if !yes {
                confirm("the box and all files in it, its home included", &name)?;
            }
            boxes.remove(&name)?;
        }
        Command::Run { name, dir, command } => {
            let connection = connect(&boxes, name.as_deref())?.1;
            let size = session::terminal_size();
            let run = Run { environment: None, command, folder: dir.map(folder), variables: session::variables(size.is_some()), size };
            return session::run(connection, run);
        }
        Command::Shell { name, terminal, dir } => {
            let (name, connection) = connect(&boxes, name.as_deref())?;
            let hint = |terminal: &str| format!("hangar box shell {name} --terminal {terminal}");
            return session::shell(connection, None, terminal, dir.map(folder), hint);
        }
        Command::Terminals { name, json } => {
            match connect(&boxes, name.as_deref())?.1.ask(Request::Terminals { environment: None }, &mut progress)? {
                Reply::Terminals(terminals) => list_terminals(&terminals, json)?,
                _ => bail!("Unexpected answer from the box"),
            }
        }
        Command::Close { name, terminal } => {
            connect(&boxes, Some(&name))?.1.ask(Request::CloseTerminal { environment: None, name: terminal }, &mut progress)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn progress(text: &str) {
    eprintln!("{text}...");
}

pub fn connect(boxes: &Boxes, name: Option<&str>) -> Result<(String, Connection)> {
    let name = boxes.find(name)?;
    let connection = boxes.connect(&name, &mut progress)?;
    Ok((name, connection))
}

/// The folder in the box that the person means. Shells replace `~` by the home on this computer, for which
/// the box has the person's home there.
pub fn folder(folder: String) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match Path::new(&folder).strip_prefix(&home) {
        Ok(rest) if !home.is_empty() => format!("~/{}", rest.display()),
        _ => folder,
    }
}

/// Asks the person to type the name of what is about to be deleted.
pub fn confirm(what: &str, name: &str) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("This deletes {what}. Add --yes to go ahead");
    }
    eprint!("This deletes {what}. Type {name} to go ahead: ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if answer.trim() != name {
        bail!("Nothing was deleted");
    }
    Ok(())
}

fn list(boxes: Vec<(Settings, Status)>, json: bool) -> Result<()> {
    let boxes: Vec<_> = boxes
        .into_iter()
        .map(|(Settings { name, box_type, template, created, .. }, status)| Listed { name, box_type, template, status, created })
        .collect();
    if json {
        println!("{}", serde_json::to_string(&boxes)?);
        return Ok(());
    }
    let rows = boxes.iter().map(|listed| {
        let status = match listed.status {
            Status::Running => "running",
            Status::Stopped => "stopped",
            Status::Unavailable => "unavailable",
        };
        let box_type = match listed.box_type {
            Type::Vm => "vm",
            Type::Container => "container",
        };
        [listed.name.clone(), status.into(), box_type.into(), listed.template.clone()]
    });
    print_table(["NAME", "STATUS", "TYPE", "FROM"], rows.collect());
    Ok(())
}

pub fn list_terminals(terminals: &[TerminalInfo], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(terminals)?);
        return Ok(());
    }
    let rows = terminals.iter().map(|terminal| {
        // It is whatever a program wrote.
        let title = terminal.title.chars().filter(|c| !c.is_control()).collect();
        [terminal.name.clone(), terminal.clients.to_string(), title]
    });
    print_table(["NAME", "ATTACHED", "TITLE"], rows.collect());
    Ok(())
}

pub fn print_table<const N: usize>(head: [&str; N], rows: Vec<[String; N]>) {
    let rows: Vec<_> = std::iter::once(head.map(str::to_owned)).chain(rows).collect();
    let widths: [usize; N] = std::array::from_fn(|i| rows.iter().map(|row| row[i].chars().count()).max().unwrap_or(0));
    for row in rows {
        let line: String = row.iter().zip(widths).map(|(cell, width)| format!("{cell:width$}  ")).collect();
        println!("{}", line.trim_end());
    }
}
