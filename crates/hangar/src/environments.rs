//! The commands for environments, which people use most.

use std::io::{ErrorKind, IsTerminal, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener};
use std::process::ExitCode;
use std::thread;

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand};
use hangar_box::{Boxes, Size, Status, Type};
use hangar_proto::{Change, EnvironmentInfo, EnvironmentStatus, Limits, Reply, Request, Run};
use serde::Serialize;

use crate::boxes::{confirm, connect, folder, list_terminals, print_table, progress};
use crate::session;

/// The box that someone without one is offered.
const FIRST_BOX: &str = "main";

#[derive(Subcommand)]
pub enum Command {
    /// Make an environment and start it
    Create {
        name: String,
        /// The folder in the box that it is for, which is made if needed. The home if left out
        #[arg(long)]
        dir: Option<String>,
        #[command(flatten)]
        place: Place,
    },
    /// List the environments of all boxes
    List {
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
    },
    /// Start an environment. Other commands do so too, when they need it
    Start(Named),
    /// Stop an environment and all that runs in it
    Stop(Named),
    /// Pause all that runs in an environment
    Freeze(Named),
    /// Go on with a frozen environment
    Thaw(Named),
    /// Delete an environment, with its containers and volumes. The box's files stay
    Remove {
        #[command(flatten)]
        named: Named,
        /// Don't ask
        #[arg(long)]
        yes: bool,
    },
    /// Run a program in an environment
    Run {
        #[command(flatten)]
        named: Named,
        /// The folder to run it in, rather than the environment's
        #[arg(long)]
        dir: Option<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Open a terminal in an environment. It stays when the connection ends
    Shell {
        #[command(flatten)]
        named: Named,
        /// The terminal to go back to, or a name for a new one
        #[arg(long)]
        terminal: Option<String>,
        /// The folder a new terminal starts in, rather than the environment's
        #[arg(long)]
        dir: Option<String>,
    },
    /// List an environment's terminals
    Terminals {
        #[command(flatten)]
        named: Named,
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
    },
    /// Close an environment's terminal and the shell in it
    Close {
        #[command(flatten)]
        named: Named,
        terminal: String,
    },
    /// Limit what all that runs in an environment may use together
    Limit {
        #[command(flatten)]
        named: Named,
        #[command(flatten)]
        limits: LimitOptions,
    },
    /// Reach an environment's ports from this computer
    Forward {
        #[command(flatten)]
        named: Named,
        /// `3000`, or `8080:3000` to have port 3000 at 8080 here
        #[arg(required = true, value_parser = ports)]
        ports: Vec<(u16, u16)>,
    },
}

#[derive(Args)]
pub struct Place {
    /// The box, which may be left out if there is only one
    #[arg(long = "box", env = "HANGAR_BOX", value_name = "BOX")]
    box_name: Option<String>,
}

#[derive(Args)]
pub struct Named {
    /// The environment
    name: String,
    #[command(flatten)]
    place: Place,
}

#[derive(Args)]
#[group(required = true, multiple = true)]
pub struct LimitOptions {
    /// As in `512M` or `8G`, or `none`. When it runs out, Linux ends a program in the environment
    #[arg(long, value_parser = memory)]
    memory: Option<u64>,
    /// How many processors' time, as in `2` or `0.5`, or `none`
    #[arg(long, value_parser = processors)]
    cpus: Option<f64>,
}

/// An environment as programs read it. The format is stable.
#[derive(Serialize)]
struct Listed {
    #[serde(rename = "box")]
    box_name: String,
    name: String,
    folder: String,
    status: EnvironmentStatus,
    created: u64,
    limits: Limits,
}

pub fn run(command: Command) -> Result<ExitCode> {
    let boxes = Boxes::open()?;
    match command {
        Command::Create { name, dir, place } => {
            if place.box_name.is_none() && boxes.list()?.is_empty() {
                offer_box(&boxes)?;
            }
            let folder = dir.map(folder).unwrap_or_default();
            change(&boxes, &place, Request::CreateEnvironment { name, folder })?;
        }
        Command::List { json } => list(&boxes, json)?,
        Command::Start(named) => change_to(&boxes, named, Change::Start)?,
        Command::Stop(named) => change_to(&boxes, named, Change::Stop)?,
        Command::Freeze(named) => change_to(&boxes, named, Change::Freeze)?,
        Command::Thaw(named) => change_to(&boxes, named, Change::Thaw)?,
        Command::Remove { named, yes } => {
            if !yes {
                confirm("the environment with its containers and volumes, but not the box's files", &named.name)?;
            }
            change_to(&boxes, named, Change::Remove)?;
        }
        Command::Run { named, dir, command } => {
            let connection = connect(&boxes, named.place.box_name.as_deref())?.1;
            let size = session::terminal_size();
            let (environment, folder) = (Some(named.name), dir.map(folder));
            return session::run(connection, Run { environment, command, folder, variables: session::variables(size.is_some()), size });
        }
        Command::Shell { named: Named { name, place }, terminal, dir } => {
            let connection = connect(&boxes, place.box_name.as_deref())?.1;
            let hint = |terminal: &str| format!("hangar shell {name} --terminal {terminal}");
            return session::shell(connection, Some(name.clone()), terminal, dir.map(folder), hint);
        }
        Command::Terminals { named, json } => match ask(&boxes, &named.place, Request::Terminals { environment: Some(named.name) })? {
            Reply::Terminals(terminals) => list_terminals(&terminals, json)?,
            _ => bail!("Unexpected answer from the box"),
        },
        Command::Close { named, terminal } => {
            ask(&boxes, &named.place, Request::CloseTerminal { environment: Some(named.name), name: terminal })?;
        }
        Command::Limit { named, limits: LimitOptions { memory, cpus } } => {
            let limits = Limits { memory, processors: cpus };
            change(&boxes, &named.place, Request::LimitEnvironment { name: named.name, limits })?;
        }
        Command::Forward { named, ports } => forward(&boxes, named, &ports)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn ask(boxes: &Boxes, place: &Place, request: Request) -> Result<Reply> {
    connect(boxes, place.box_name.as_deref())?.1.ask(request, &mut progress)
}

/// Also has this computer know of the box's environments when the box is stopped.
fn change(boxes: &Boxes, place: &Place, request: Request) -> Result<()> {
    let (name, connection) = connect(boxes, place.box_name.as_deref())?;
    connection.ask(request, &mut progress)?;
    boxes.environments(&name, Status::Running)?;
    Ok(())
}

fn change_to(boxes: &Boxes, named: Named, change_to: Change) -> Result<()> {
    change(boxes, &named.place, Request::ChangeEnvironment { name: named.name, change: change_to })
}

fn offer_box(boxes: &Boxes) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("There is no box yet, which holds environments. Make one with: hangar box create {FIRST_BOX} --type vm (or container)");
    }
    eprintln!("There is no box yet, which holds environments. One with Ubuntu can be made now, of either type:");
    eprintln!("  vm         a virtual machine, which keeps what runs in it away from this computer");
    eprintln!("  container  a privileged Docker container, which is lighter and prevents only accidents");
    eprint!("Type: ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    let box_type = match answer.trim() {
        "vm" => Type::Vm,
        "container" => Type::Container,
        _ => bail!("No box was made. For all choices, see: hangar box create --help"),
    };
    boxes.create(FIRST_BOX, box_type, "ubuntu", Size::default(), &mut progress)
}

fn list(boxes: &Boxes, json: bool) -> Result<()> {
    let found = thread::scope(|scope| {
        let boxes_and_threads: Vec<_> = boxes
            .list()?
            .into_iter()
            .map(|(settings, status)| {
                let name = settings.name.clone();
                (settings.name, scope.spawn(move || boxes.environments(&name, status)))
            })
            .collect();
        let mut found = vec![];
        for (box_name, thread) in boxes_and_threads {
            let environments = thread.join().map_err(|_| anyhow::anyhow!("Couldn't ask the box {box_name}"))??;
            found.extend(environments.into_iter().map(|EnvironmentInfo { name, folder, status, created, limits }| Listed {
                box_name: box_name.clone(),
                name,
                folder,
                status,
                created,
                limits,
            }));
        }
        anyhow::Ok(found)
    })?;
    if json {
        println!("{}", serde_json::to_string(&found)?);
        return Ok(());
    }
    let rows = found.into_iter().map(|listed| {
        let status = match listed.status {
            EnvironmentStatus::Running => "running",
            EnvironmentStatus::Frozen => "frozen",
            EnvironmentStatus::Stopped => "stopped",
        };
        [listed.name, status.into(), listed.box_name, listed.folder]
    });
    print_table(["NAME", "STATUS", "BOX", "FOLDER"], rows.collect());
    Ok(())
}

fn ports(text: &str) -> Result<(u16, u16), String> {
    let port = |text: &str| text.parse().ok().filter(|&port| port > 0).ok_or(format!("{text:?} is no port"));
    match text.split_once(':') {
        Some((here, there)) => Ok((port(here)?, port(there)?)),
        None => port(text).map(|port| (port, port)),
    }
}

fn forward(boxes: &Boxes, named: Named, ports: &[(u16, u16)]) -> Result<()> {
    let mut listeners = vec![];
    for &(here, there) in ports {
        // Programs that look up `localhost` may try either.
        for address in [IpAddr::from(Ipv4Addr::LOCALHOST), IpAddr::from(Ipv6Addr::LOCALHOST)] {
            match TcpListener::bind((address, here)) {
                Err(error) if address.is_ipv6() && error.kind() != ErrorKind::AddrInUse => {}
                listener => {
                    let listener = listener.with_context(|| format!("Couldn't use port {here} here. For another, write PORT:{there}"))?;
                    listeners.push((listener, there));
                }
            }
        }
    }
    let connection = connect(boxes, named.place.box_name.as_deref())?.1;
    for (here, there) in ports {
        eprintln!("localhost:{here} leads to port {there} of {}", named.name);
    }
    session::forward(connection, named.name, listeners)
}

/// A number of bytes, as in `512M` or `8G`, with zero for no limit.
pub fn memory(text: &str) -> Result<u64, String> {
    if text == "none" {
        return Ok(0);
    }
    let (number, unit) = match text.to_ascii_uppercase().trim_end_matches('B').trim_end_matches('I') {
        text if text.ends_with('M') => (text.trim_end_matches('M').to_owned(), 1u64 << 20),
        text if text.ends_with('G') => (text.trim_end_matches('G').to_owned(), 1 << 30),
        _ => return Err("write it as in 512M or 8G, or none".to_owned()),
    };
    let bytes = number.parse::<f64>().ok().map(|number| number * unit as f64).filter(|bytes| bytes.is_finite());
    match bytes {
        Some(bytes) if bytes >= (16 << 20) as f64 => Ok(bytes as u64),
        Some(_) => Err("it has to be 16M or more".to_owned()),
        None => Err("write it as in 512M or 8G, or none".to_owned()),
    }
}

fn processors(text: &str) -> Result<f64, String> {
    match text.parse() {
        _ if text == "none" => Ok(0.0),
        Ok(number) if (0.01..=4096.0).contains(&number) => Ok(number),
        _ => Err("write it as in 2 or 0.5, or none".to_owned()),
    }
}
