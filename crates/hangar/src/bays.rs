//! The commands for bays: `hangar bay`.

use std::io::{ErrorKind, IsTerminal, Write};
use std::ops::ControlFlow;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::{Subcommand, ValueEnum};
use hangar_bay::{Follow, Found, New, Size, Status, Type};
use hangar_proto::{Reply, Request, Run};
use hangar_types::{Bay, TerminalInfo};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use serde::Serialize;

use crate::environments::memory;
use crate::location::Location;
use crate::session;
use crate::stats::size;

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
        /// The most that a VM's files take on the disk, as in `100G`. As much as there is if left out
        #[arg(long, value_parser = memory)]
        disk: Option<u64>,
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
        #[arg(long, value_parser = memory, required_unless_present_any = ["cpus", "disk"])]
        memory: Option<u64>,
        /// How many processors it has
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=64))]
        cpus: Option<u8>,
        /// The most that its files take on the disk, as in `100G`
        #[arg(long, value_parser = memory)]
        disk: Option<u64>,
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
    /// Make another bay that is like this one now, its home included. It starts when it is used
    ///
    /// For one that is like a snapshot, see `hangar snapshot restore --as`.
    Copy {
        name: String,
        /// What to call the new one
        new: String,
    },
    /// Start a bay. Other commands do so too, when they need it
    Start { name: String },
    /// Stop a bay and all that runs in it
    Stop { name: String },
    /// Put a VM aside with all that runs in it, until it is used again
    ///
    /// Its memory is written to the disk, and is free for other programs. What runs in it goes on where it was, also after this computer
    /// was restarted, but its connections to elsewhere are gone.
    Suspend {
        #[arg(required_unless_present = "all")]
        name: Option<String>,
        /// All VMs that run, as before the computer is restarted
        #[arg(long, conflicts_with = "name")]
        all: bool,
    },
    /// Free disk space: delete build caches of Docker, and images without a name that no container uses
    ///
    /// Containers and volumes stay.
    Clean {
        /// The bay, which may be left out if there is only one
        name: Option<String>,
        /// Also delete images with a name that no container uses, those built here included
        #[arg(long)]
        images: bool,
    },
    /// Delete a bay and all files in it, its home included, and its snapshots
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
    /// A container, which is lighter. On this computer, it is a privileged one of Docker's, and prevents only accidents
    Container,
}

pub fn run(command: Command, location: &Location) -> Result<ExitCode> {
    match command {
        Command::Create { name, from, bay_type, memory, cpus, disk, share, share_read_only } => {
            let bay_type = match bay_type {
                BayType::Vm => Type::Vm,
                BayType::Container if location.here().is_ok() && (memory.is_some() || cpus.is_some() || disk.is_some()) => {
                    bail!("Only a VM has a size. A container uses what there is")
                }
                BayType::Container => Type::Container,
            };
            let share = share.into_iter().map(|folder| (folder, false));
            let folders: Vec<_> = share.chain(share_read_only.into_iter().map(|folder| (folder, true))).collect();
            let size = Size { memory, processors: cpus, disk };
            location.create(New { name: &name, bay_type, template: &from, size, folders: &folders, user: None, files: None })?;
        }
        Command::List { watch: true, .. } => {
            watch(location, Follow::Bays, |found| found.into_iter().map(|found| found.bay).collect::<Vec<_>>())?;
        }
        Command::List { json, .. } => list(&location.bays()?, json)?,
        Command::Resize { name, memory, cpus, disk } => {
            if location.resize(&name, Size { memory, processors: cpus, disk })? != Status::Stopped {
                eprintln!("The bay {name} keeps its old size until it is stopped and started again");
            }
        }
        Command::Share { name, folder, read_only } => {
            if location.here()?.share(&name, &folder, read_only)? != Status::Stopped {
                eprintln!("The bay {name} has the folder once it is stopped and started again");
            }
        }
        Command::Unshare { name, folder } => {
            if location.here()?.unshare(&name, &folder)? != Status::Stopped {
                eprintln!("The bay {name} has the folder until it is stopped and started again");
            }
        }
        Command::Rebuild { name, from, yes } => {
            let name = location.find(Some(&name))?;
            if !yes {
                let what = "what is installed in the bay and all its files outside /home, and ends what runs in it";
                confirm(&format!("{what}{}", location.described()), &name)?;
            }
            location.rebuild(&name, from)?;
        }
        Command::Copy { name, new } => match location {
            Location::Here(bays) => bays.copy(&name, None, &new, &mut progress)?,
            Location::Server(_) => bail!("On a server, make a backup, and a new bay of it: hangar backup restore ID --as {new}"),
        },
        Command::Start { name } => location.start(&name)?,
        Command::Stop { name } => location.stop(&name)?,
        Command::Suspend { name: Some(name), .. } => location.suspend(&name)?,
        Command::Suspend { name: None, .. } => suspend_all(location)?,
        Command::Clean { name, images } => {
            let connection = location.connect(name.as_deref())?.1;
            let Reply::Cleaned { freed, left_out } = connection.ask(Request::Clean { images }, &mut progress)? else {
                bail!("Unexpected answer from the bay");
            };
            println!("Freed {}", size(freed));
            if !left_out.is_empty() {
                eprintln!("Left out, as they are frozen, or stopped with containers that would start: {}", left_out.join(", "));
            }
        }
        Command::Remove { name, yes } => {
            let name = location.find(Some(&name))?;
            if !yes {
                let snapshots = match location {
                    Location::Here(bays) if !bays.snapshots(Some(&name))?.is_empty() => ", and its snapshots",
                    _ => "",
                };
                confirm(&format!("the bay and all files in it, its home included{snapshots}{}", location.described()), &name)?;
            }
            location.remove(&name)?;
        }
        Command::Run { name, dir, command } => {
            let connection = location.connect(name.as_deref())?.1;
            let size = session::terminal_size();
            let run = Run { environment: None, command, folder: dir.map(folder), variables: session::variables(size.is_some()), size };
            return session::run(connection, run);
        }
        Command::Shell { name, terminal, dir } => {
            let (name, connection) = location.connect(name.as_deref())?;
            let hint = |terminal: &str| format!("hangar bay shell {name} --terminal {terminal}");
            return session::shell(connection, None, terminal, dir.map(folder), hint);
        }
        Command::Terminals { name, json } => {
            match location.connect(name.as_deref())?.1.ask(Request::Terminals { environment: None }, &mut progress)? {
                Reply::Terminals(terminals) => list_terminals(&terminals, json)?,
                _ => bail!("Unexpected answer from the bay"),
            }
        }
        Command::Close { name, terminal } => {
            location.connect(Some(&name))?.1.ask(Request::CloseTerminal { environment: None, name: terminal }, &mut progress)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn progress(text: &str) {
    eprintln!("{}...", plain(text));
}

/// The text without what a terminal would take as commands. It may come from a server or a bay.
pub fn plain(text: &str) -> String {
    text.chars().filter(|&c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

/// The folder in the bay that the person means. Shells replace `~` by the home on this computer, for which
/// the bay has the person's home there.
pub fn folder(folder: String) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let home = home.trim_end_matches('/');
    match folder.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}"),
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

/// Writes what `list` makes of the bays, and again each time that it is something else, until nobody reads it.
pub fn watch<T: Serialize>(location: &Location, follow: Follow, list: impl Fn(Vec<Found>) -> T) -> Result<()> {
    let mut output = std::io::stdout().lock();
    let mut last = String::new();
    location.watch(follow, |found| {
        let line = serde_json::to_string(&list(found))? + "\n";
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

fn suspend_all(location: &Location) -> Result<()> {
    let bays = location.bays()?;
    let running = bays.iter().filter(|bay| bay.bay_type == Type::Vm && bay.status == Status::Running);
    let mut failed = vec![];
    // One after the other, as all write to the same disk.
    for Bay { name, .. } in running {
        eprintln!("Suspending the bay {name}");
        if let Err(error) = location.suspend(name) {
            eprintln!("{error:#}");
            failed.push(&**name);
        }
    }
    if !failed.is_empty() {
        bail!("Not suspended: {}", failed.join(", "));
    }
    Ok(())
}

fn list(bays: &[Bay], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(bays)?);
        return Ok(());
    }
    let rows = bays.iter().map(|bay| {
        let status = match bay.status {
            Status::Running => "running",
            Status::Stopped => "stopped",
            Status::Unavailable => "unavailable",
            Status::Suspended => "suspended",
        };
        let bay_type = match bay.bay_type {
            Type::Vm => "vm",
            Type::Container => "container",
        };
        [bay.name.clone(), status.into(), bay_type.into(), bay.template.clone()]
    });
    print_table(["NAME", "STATUS", "TYPE", "FROM"], rows.collect());
    Ok(())
}

pub fn list_terminals(terminals: &[TerminalInfo], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(terminals)?);
        return Ok(());
    }
    let rows = terminals.iter().map(|terminal| [terminal.name.clone(), terminal.clients.to_string(), terminal.title.clone()]);
    print_table(["NAME", "ATTACHED", "TITLE"], rows.collect());
    Ok(())
}

pub fn print_table<const N: usize>(head: [&str; N], rows: Vec<[String; N]>) {
    // Some of it is whatever a program or a server wrote.
    let one_line = |cell: String| plain(&cell).replace(['\n', '\t'], " ");
    let rows: Vec<_> = std::iter::once(head.map(str::to_owned)).chain(rows).map(|row| row.map(one_line)).collect();
    let widths: [usize; N] = std::array::from_fn(|i| rows.iter().map(|row| row[i].chars().count()).max().unwrap_or(0));
    for row in rows {
        let line: String = row.iter().zip(widths).map(|(cell, width)| format!("{cell:width$}  ")).collect();
        println!("{}", line.trim_end());
    }
}

/// A time in seconds since 1970, as the person's own clock shows it.
pub fn time(seconds: u64) -> String {
    let time = Timestamp::from_second(seconds as i64).unwrap_or_default().to_zoned(TimeZone::system());
    time.strftime("%Y-%m-%d %H:%M:%S").to_string()
}
