//! The commands for bays: `hangar bay`.

use std::io::{ErrorKind, IsTerminal, Write};
use std::ops::ControlFlow;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::{Subcommand, ValueEnum};
use hangar_bay::{Bays, Connection, Follow, Found, Settings, Size, Status, Type};
use hangar_proto::{Reply, Request, Run, Shared, TerminalInfo};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use serde::Serialize;

use crate::environments::memory;
use crate::session;

#[derive(Subcommand)]
pub enum Command {
    /// Make a bay and start it
    Create {
        name: String,
        /// What to make it from: `ubuntu`, `rocky`, or an OCI image with systemd
        #[arg(long, default_value = "ubuntu", value_name = "TEMPLATE")]
        from: String,
        /// What it is, which can't be changed later
        #[arg(long = "type", value_enum)]
        bay_type: BayType,
        /// The most memory that a VM takes, as in `8G`. Half of this computer's if left out
        #[arg(long, value_parser = memory)]
        memory: Option<u64>,
        /// How many processors a VM has. As many as this computer if left out
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=64))]
        cpus: Option<u8>,
        /// A folder of this computer that the bay has too, at the same place in its home. Can be given several times
        #[arg(long, value_name = "FOLDER")]
        share: Vec<PathBuf>,
        /// The same for a folder that the bay can only read
        #[arg(long, value_name = "FOLDER")]
        share_read_only: Vec<PathBuf>,
    },
    /// List the bays
    List {
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
        /// Go on, and write the whole list again on a line of its own after each change
        #[arg(long, requires = "json")]
        watch: bool,
    },
    /// Change how much of this computer a VM may use, from its next start on
    Resize {
        name: String,
        /// The most memory that it takes, as in `8G`
        #[arg(long, value_parser = memory, required_unless_present = "cpus")]
        memory: Option<u64>,
        /// How many processors it has
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=64))]
        cpus: Option<u8>,
    },
    /// Have a folder of this computer in a bay too, from its next start on
    ///
    /// A folder in the home is at the same place in the bay's home, and any other at the same path. Files that the bay has
    /// there are covered, and are back once the folder isn't shared any more.
    Share {
        name: String,
        folder: PathBuf,
        /// Let the bay only read it
        #[arg(long)]
        read_only: bool,
    },
    /// Stop sharing a folder with a bay, from its next start on. Its files stay on this computer
    Unshare { name: String, folder: PathBuf },
    /// Give a bay a new system, and keep its homes and environments
    Rebuild {
        name: String,
        /// What to make it from, as for `create`. What the bay was made from if left out
        #[arg(long, value_name = "TEMPLATE")]
        from: Option<String>,
        /// Don't ask
        #[arg(long)]
        yes: bool,
    },
    /// Start a bay. Other commands do so too, when they need it
    Start { name: String },
    /// Stop a bay and all that runs in it
    Stop { name: String },
    /// Delete a bay and all files in it, its home included
    Remove {
        name: String,
        /// Don't ask
        #[arg(long)]
        yes: bool,
    },
    /// Run a program in a bay, outside its environments
    Run {
        /// The bay, which may be left out if there is only one
        name: Option<String>,
        /// The folder to run it in, rather than the home
        #[arg(long)]
        dir: Option<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Open a terminal in a bay. It stays when the connection ends
    Shell {
        /// The bay, which may be left out if there is only one
        name: Option<String>,
        /// The terminal to go back to, or a name for a new one
        #[arg(long)]
        terminal: Option<String>,
        /// The folder a new terminal starts in, rather than the home
        #[arg(long)]
        dir: Option<String>,
    },
    /// List a bay's terminals
    Terminals {
        /// The bay, which may be left out if there is only one
        name: Option<String>,
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
    },
    /// Close a bay's terminal and the shell in it
    Close { name: String, terminal: String },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum BayType {
    /// A virtual machine, which keeps what runs in it away from this computer
    Vm,
    /// A privileged Docker container, which is lighter and prevents only accidents
    Container,
}

/// A bay as programs read it. The format is stable.
#[derive(Serialize)]
struct Listed {
    name: String,
    #[serde(rename = "type")]
    bay_type: Type,
    template: String,
    status: Status,
    created: u64,
    /// None for a container, which uses what there is.
    size: Option<ListedSize>,
    /// Folders that it shares from its next start on.
    shared: Vec<ListedShared>,
}

#[derive(Serialize)]
struct ListedShared {
    /// On this computer.
    folder: String,
    /// In the bay, with `~/` for its home.
    path: String,
    read_only: bool,
}

/// What a VM has from its next start on. One that runs may still have another.
#[derive(Serialize)]
struct ListedSize {
    /// In bytes.
    memory: u64,
    processors: u8,
}

pub fn run(command: Command) -> Result<ExitCode> {
    let bays = Bays::open()?;
    match command {
        Command::Create { name, from, bay_type, memory, cpus, share, share_read_only } => {
            let bay_type = match bay_type {
                BayType::Vm => Type::Vm,
                BayType::Container if memory.is_some() || cpus.is_some() => bail!("Only a VM has a size. A container uses what there is"),
                BayType::Container => Type::Container,
            };
            let share = share.into_iter().map(|folder| (folder, false));
            let folders: Vec<_> = share.chain(share_read_only.into_iter().map(|folder| (folder, true))).collect();
            bays.create(&name, bay_type, &from, Size { memory, processors: cpus }, &folders, &mut progress)?;
        }
        Command::List { watch: true, .. } => {
            watch(&bays, Follow::Bays, |found| found.into_iter().map(|bay| listed(bay.settings, bay.status)).collect::<Result<Vec<_>>>())?;
        }
        Command::List { json, .. } => list(bays.list()?, json)?,
        Command::Resize { name, memory, cpus } => {
            if bays.resize(&name, Size { memory, processors: cpus })? == Status::Running {
                eprintln!("The bay {name} keeps its old size until it is stopped and started again");
            }
        }
        Command::Share { name, folder, read_only } => {
            if bays.share(&name, &folder, read_only)? == Status::Running {
                eprintln!("The bay {name} has the folder once it is stopped and started again");
            }
        }
        Command::Unshare { name, folder } => {
            if bays.unshare(&name, &folder)? == Status::Running {
                eprintln!("The bay {name} has the folder until it is stopped and started again");
            }
        }
        Command::Rebuild { name, from, yes } => {
            let name = bays.find(Some(&name))?;
            if !yes {
                confirm("what is installed in the bay and all its files outside /home, and ends what runs in it", &name)?;
            }
            bays.rebuild(&name, from.as_deref(), &mut progress)?;
        }
        Command::Start { name } => bays.start(&name, &mut progress)?,
        Command::Stop { name } => bays.stop(&name)?,
        Command::Remove { name, yes } => {
            let name = bays.find(Some(&name))?;
            if !yes {
                confirm("the bay and all files in it, its home included", &name)?;
            }
            bays.remove(&name)?;
        }
        Command::Run { name, dir, command } => {
            let connection = connect(&bays, name.as_deref())?.1;
            let size = session::terminal_size();
            let run = Run { environment: None, command, folder: dir.map(folder), variables: session::variables(size.is_some()), size };
            return session::run(connection, run);
        }
        Command::Shell { name, terminal, dir } => {
            let (name, connection) = connect(&bays, name.as_deref())?;
            let hint = |terminal: &str| format!("hangar bay shell {name} --terminal {terminal}");
            return session::shell(connection, None, terminal, dir.map(folder), hint);
        }
        Command::Terminals { name, json } => {
            match connect(&bays, name.as_deref())?.1.ask(Request::Terminals { environment: None }, &mut progress)? {
                Reply::Terminals(terminals) => list_terminals(&terminals, json)?,
                _ => bail!("Unexpected answer from the bay"),
            }
        }
        Command::Close { name, terminal } => {
            connect(&bays, Some(&name))?.1.ask(Request::CloseTerminal { environment: None, name: terminal }, &mut progress)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn progress(text: &str) {
    eprintln!("{text}...");
}

pub fn connect(bays: &Bays, name: Option<&str>) -> Result<(String, Connection)> {
    let name = bays.find(name)?;
    let connection = bays.connect(&name, &mut progress)?;
    Ok((name, connection))
}

/// The folder in the bay that the person means. Shells replace `~` by the home on this computer, for which
/// the bay has the person's home there.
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

fn listed(Settings { name, bay_type, template, created, size, shared, .. }: Settings, status: Status) -> Result<Listed> {
    let size = match bay_type {
        Type::Vm => Some(size.resolve().map(|(memory, processors)| ListedSize { memory, processors })?),
        Type::Container => None,
    };
    let shared = shared.into_iter().map(|Shared { folder, path, read_only }| ListedShared { folder, path, read_only });
    Ok(Listed { name, bay_type, template, status, created, size, shared: shared.collect() })
}

/// Writes what `list` makes of the bays, and again each time that it is something else, until nobody reads it.
pub fn watch<T: Serialize>(bays: &Bays, follow: Follow, list: impl Fn(Vec<Found>) -> Result<T>) -> Result<()> {
    let mut output = std::io::stdout().lock();
    let mut last = String::new();
    bays.watch(follow, |found| {
        let line = serde_json::to_string(&list(found)?)? + "\n";
        if line != last {
            match output.write_all(line.as_bytes()).and_then(|()| output.flush()) {
                Err(error) if error.kind() == ErrorKind::BrokenPipe => return Ok(ControlFlow::Break(())),
                written => written?,
            }
            last = line;
        }
        // Otherwise that would show only at the next change, which may never come. macOS says it only to those who wait for
        // something, which here never happens.
        let mut wait = [PollFd::new(output.as_fd(), PollFlags::POLLPRI)];
        poll(&mut wait, PollTimeout::ZERO)?;
        let is_closed = wait[0].revents().is_some_and(|events| events.intersects(PollFlags::POLLERR | PollFlags::POLLHUP));
        Ok(if is_closed { ControlFlow::Break(()) } else { ControlFlow::Continue(()) })
    })
}

fn list(bays: Vec<(Settings, Status)>, json: bool) -> Result<()> {
    let bays: Vec<_> = bays.into_iter().map(|(settings, status)| listed(settings, status)).collect::<Result<_>>()?;
    if json {
        println!("{}", serde_json::to_string(&bays)?);
        return Ok(());
    }
    let rows = bays.iter().map(|listed| {
        let status = match listed.status {
            Status::Running => "running",
            Status::Stopped => "stopped",
            Status::Unavailable => "unavailable",
        };
        let bay_type = match listed.bay_type {
            Type::Vm => "vm",
            Type::Container => "container",
        };
        [listed.name.clone(), status.into(), bay_type.into(), listed.template.clone()]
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
