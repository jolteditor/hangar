//! The commands for environments, which people use most.

use std::io::{ErrorKind, IsTerminal, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener};
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand};
use hangar_bay::{Follow, New, Size, Type};
use hangar_proto::{Change, EnvironmentStatus, Limits, Reply, Request, Run};
use hangar_types::Environment;

use crate::bays::{confirm, folder, list_terminals, print_table, progress, watch};
use crate::location::Location;
use crate::session;

/// The bay that someone without one is offered.
const FIRST_BAY: &str = "main";

#[derive(Subcommand)]
pub enum Command {
    /// Make an environment and start it
    Create {
        name: String,
        /// The folder in the bay that it is for, which is made if needed. The home if left out
        #[arg(long)]
        dir: Option<String>,
        #[command(flatten)]
        place: Place,
    },
    /// List the environments of all bays
    List {
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
        /// Go on, and write the whole list again on a line of its own after each change
        #[arg(long, requires = "json")]
        watch: bool,
    },
    /// Start an environment. Other commands do so too, when they need it
    Start(Named),
    /// Stop an environment and all that runs in it
    Stop(Named),
    /// Pause all that runs in an environment
    Freeze(Named),
    /// Go on with a frozen environment
    Thaw(Named),
    /// Delete an environment, with its containers and volumes. The bay's files stay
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
    /// The bay, which may be left out if there is only one
    #[arg(long = "bay", env = "HANGAR_BAY", value_name = "BAY")]
    pub bay_name: Option<String>,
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

pub fn run(command: Command, location: &Location) -> Result<ExitCode> {
    match command {
        Command::Create { name, dir, place } => {
            if place.bay_name.is_none() && location.bays()?.is_empty() {
                offer_bay(location)?;
            }
            let folder = dir.map(folder).unwrap_or_default();
            change(location, &place, Request::CreateEnvironment { name, folder })?;
        }
        Command::List { watch: true, .. } => {
            watch(location, Follow::Environments, |found| {
                found.into_iter().flat_map(|found| found.environments).map(|(environment, _)| environment).collect::<Vec<_>>()
            })?;
        }
        Command::List { json, .. } => list(&location.environments()?, json)?,
        Command::Start(named) => change_to(location, named, Change::Start)?,
        Command::Stop(named) => change_to(location, named, Change::Stop)?,
        Command::Freeze(named) => change_to(location, named, Change::Freeze)?,
        Command::Thaw(named) => change_to(location, named, Change::Thaw)?,
        Command::Remove { named, yes } => {
            if !yes {
                let what = "the environment with its containers and volumes, but not the bay's files";
                confirm(&format!("{what}{}", location.described()), &named.name)?;
            }
            change_to(location, named, Change::Remove)?;
        }
        Command::Run { named, dir, command } => {
            let connection = location.connect(named.place.bay_name.as_deref())?.1;
            let size = session::terminal_size();
            let (environment, folder) = (Some(named.name), dir.map(folder));
            return session::run(connection, Run { environment, command, folder, variables: session::variables(size.is_some()), size });
        }
        Command::Shell { named: Named { name, place }, terminal, dir } => {
            let connection = location.connect(place.bay_name.as_deref())?.1;
            let hint = |terminal: &str| format!("hangar shell {name} --terminal {terminal}");
            return session::shell(connection, Some(name.clone()), terminal, dir.map(folder), hint);
        }
        Command::Terminals { named, json } => match ask(location, &named.place, Request::Terminals { environment: Some(named.name) })? {
            Reply::Terminals(terminals) => list_terminals(&terminals, json)?,
            _ => bail!("Unexpected answer from the bay"),
        },
        Command::Close { named, terminal } => {
            ask(location, &named.place, Request::CloseTerminal { environment: Some(named.name), name: terminal })?;
        }
        Command::Limit { named, limits: LimitOptions { memory, cpus } } => {
            let limits = Limits { memory, processors: cpus };
            change(location, &named.place, Request::LimitEnvironment { name: named.name, limits })?;
        }
        Command::Forward { named, ports } => forward(location, named, &ports)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn ask(location: &Location, place: &Place, request: Request) -> Result<Reply> {
    location.connect(place.bay_name.as_deref())?.1.ask(request, &mut progress)
}

/// Also has this computer know of the bay's environments when the bay is stopped.
fn change(location: &Location, place: &Place, request: Request) -> Result<()> {
    let (name, connection) = location.connect(place.bay_name.as_deref())?;
    connection.ask(request, &mut progress)?;
    location.remember(&name)
}

fn change_to(location: &Location, named: Named, change_to: Change) -> Result<()> {
    change(location, &named.place, Request::ChangeEnvironment { name: named.name, change: change_to })
}

fn offer_bay(location: &Location) -> Result<()> {
    let is_here = matches!(location, Location::Here(_));
    if !std::io::stdin().is_terminal() {
        let types = if is_here { " (or container)" } else { "" };
        bail!("There is no bay yet, which holds environments. Make one with: hangar bay create {FIRST_BAY} --type vm{types}");
    }
    let answer = |question: &str| -> Result<String> {
        eprint!("{question}");
        std::io::stderr().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        Ok(answer.trim().to_owned())
    };
    let bay_type = if let Location::Server(remote) = location {
        eprintln!("There is no bay yet on the server {}, which holds environments. One with Ubuntu can be made now.", remote.name);
        (answer("Make it? [y/N] ")?.to_lowercase() == "y").then_some(Type::Vm)
    } else {
        eprintln!("There is no bay yet, which holds environments. One with Ubuntu can be made now, of either type:");
        eprintln!("  vm         a virtual machine, which keeps what runs in it away from this computer");
        eprintln!("  container  a privileged Docker container, which is lighter and prevents only accidents");
        match answer("Type: ")?.as_str() {
            "vm" => Some(Type::Vm),
            "container" => Some(Type::Container),
            _ => None,
        }
    };
    let Some(bay_type) = bay_type else { bail!("No bay was made. For all choices, see: hangar bay create --help") };
    location.create(New { name: FIRST_BAY, bay_type, template: "ubuntu", size: Size::default(), folders: &[], user: None, files: None })
}

fn list(environments: &[Environment], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(environments)?);
        return Ok(());
    }
    let rows = environments.iter().map(|environment| {
        let status = match environment.status {
            EnvironmentStatus::Running => "running",
            EnvironmentStatus::Frozen => "frozen",
            EnvironmentStatus::Stopped => "stopped",
        };
        [environment.name.clone(), status.into(), environment.bay.clone(), environment.folder.clone()]
    });
    print_table(["NAME", "STATUS", "BAY", "FOLDER"], rows.collect());
    Ok(())
}

fn ports(text: &str) -> Result<(u16, u16), String> {
    let port = |text: &str| text.parse().ok().filter(|&port| port > 0).ok_or(format!("{text:?} is no port"));
    match text.split_once(':') {
        Some((here, there)) => Ok((port(here)?, port(there)?)),
        None => port(text).map(|port| (port, port)),
    }
}

fn forward(location: &Location, named: Named, ports: &[(u16, u16)]) -> Result<()> {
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
    let connection = location.connect(named.place.bay_name.as_deref())?.1;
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
