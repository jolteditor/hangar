//! The servers that the person signed in to, and which of them commands are about.

use std::fs::{self, File};
use std::io::{ErrorKind, IsTerminal, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::thread;

use anyhow::{Context as _, Result, anyhow, bail};
use clap::Args;
use hangar_bay::Bays;
use hangar_link::Server;
use hangar_types::api::{BeginSignIn, ChangePassword, FinishSignIn, GoTo, Redeem, Session, SignIn, SignOut, Ways};
use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::bays::print_table;
use crate::browser::{self, Listener};
use crate::location::{Location, Remote};

/// What this computer is called among the servers.
const LOCAL: &str = "local";

#[derive(Args)]
pub struct Login {
    /// The server's address, such as https://hangar.example.com
    address: String,
    /// What to call it here. The start of its address if left out
    #[arg(long)]
    name: Option<String>,
    /// Sign in with this name and a password. If the server has no company's accounts, you are asked for the name if it is left out
    #[arg(long, value_name = "NAME", conflicts_with_all = ["code", "link"])]
    user: Option<String>,
    /// The code that an administrator gave you, with which you choose a password
    #[arg(long)]
    code: Option<String>,
    /// Sign in with your company's account from now on, to the account here that you are signed in to, or that the code is for
    #[arg(long)]
    link: bool,
    /// Show where to sign in with your company's account, for a browser that is somewhere else
    #[arg(long)]
    no_browser: bool,
    /// Accept a server that is reached without encryption, as in a network that is encrypted itself
    #[arg(long)]
    insecure: bool,
}

/// The file with the servers. Only the person can read it.
#[derive(Default, Deserialize, Serialize)]
struct Servers {
    /// None for this computer.
    in_use: Option<String>,
    servers: Vec<SignedIn>,
}

#[derive(Clone, Deserialize, Serialize)]
struct SignedIn {
    name: String,
    address: String,
    /// The person's name there.
    person: String,
    token: String,
}

impl SignedIn {
    fn remote(&self) -> Result<Remote> {
        Ok(Remote { name: self.name.clone(), server: Server::new(&self.address, Some(self.token.clone()))? })
    }
}

impl Servers {
    fn path() -> Result<PathBuf> {
        Ok(Bays::open()?.home().join("servers.json"))
    }

    fn load() -> Result<Self> {
        let path = Self::path()?;
        match fs::read(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            text => serde_json::from_slice(&text?).with_context(|| format!("{} is damaged", path.display())),
        }
    }

    /// Changes the file, while no other command does.
    fn change<T>(change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let path = Self::path()?;
        let turn = File::create(path.with_extension("lock"))?;
        turn.lock()?;
        let mut servers = Self::load()?;
        let result = change(&mut servers)?;
        let new = path.with_extension("new");
        let _ = fs::remove_file(&new);
        let mut file = File::options().write(true).create_new(true).mode(0o600).open(&new)?;
        file.write_all(&serde_json::to_vec_pretty(&servers)?)?;
        fs::rename(new, path)?;
        Ok(result)
    }

    fn get(&self, name: &str) -> Result<&SignedIn> {
        let found = self.servers.iter().find(|server| server.name == name);
        found.with_context(|| format!("You aren't signed in to a server named {name}. For those that you are, see: hangar servers"))
    }
}

/// Where the bays are that commands are about: what is given, or else what `hangar use` chose.
pub fn location(given: Option<&str>) -> Result<Location> {
    let servers = Servers::load()?;
    match given.or(servers.in_use.as_deref()) {
        None | Some(LOCAL) => Ok(Location::Here(Bays::open()?)),
        Some(name) => Ok(Location::Server(servers.get(name)?.remote()?)),
    }
}

/// The server that commands are about, for what only a server can do.
pub fn remote(given: Option<&str>) -> Result<Remote> {
    match location(given)? {
        Location::Server(remote) => Ok(remote),
        Location::Here(_) => bail!("This is about a server. Say which with --server, or choose one with: hangar use NAME"),
    }
}

pub fn login(Login { address, name, user, code, link, no_browser, insecure }: Login) -> Result<()> {
    let server = Server::new(&address, None)?;
    if !insecure {
        server.check_encrypted()?;
    }
    let host = server.host();
    // An IP address has no start that would say something.
    let is_name = host.chars().any(char::is_alphabetic) && !host.contains(':');
    let name = name.unwrap_or_else(|| if is_name { host.split('.').next().unwrap_or(&host).to_owned() } else { host.clone() });
    if name == LOCAL || name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
        bail!("A server can't be called {name:?} here. Give it another name with --name");
    }
    if Servers::load()?.servers.iter().any(|other| other.name == name && other.address != server.address()) {
        bail!("Another server is called {name} already. Give this one another name with --name");
    }

    let computer = nix::unistd::gethostname().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let provider = if user.is_some() || code.is_some() && !link { None } else { server.get::<Ways>("/sign-in")?.provider };
    if link && provider.is_none() {
        bail!("The server {} has no company's accounts to sign in with", server.address());
    }
    let session: Session = match code {
        code if let Some(provider) = provider => {
            let mut server = server.clone();
            if link && code.is_none() {
                let now = Servers::load()?.servers.into_iter().find(|other| other.address == server.address());
                let now = now.context("Sign in with your password first, with --user, or use the code that an administrator gave you")?;
                server = Server::new(&address, Some(now.token))?;
            }
            sign_in_with(&provider, &server, code, computer, no_browser)?
        }
        Some(code) => {
            let password = new_password()?;
            server.ask("POST", "/sign-in/code", &Redeem { code, password, computer })?
        }
        None => {
            let person = user.map_or_else(|| ask("Name: ", false), Ok)?;
            let password = ask("Password: ", true)?;
            server.ask("POST", "/sign-in", &SignIn { name: person, password, computer })?
        }
    };

    let person = session.person.name;
    let new = SignedIn { name: name.clone(), address: server.address().to_owned(), person: person.clone(), token: session.token };
    let earlier = Servers::change(|servers| {
        let earlier = servers.servers.iter().position(|other| other.name == name).map(|index| servers.servers.remove(index));
        servers.servers.push(new);
        servers.servers.sort_by(|a, b| a.name.cmp(&b.name));
        servers.in_use = Some(name.clone());
        Ok(earlier)
    })?;
    if let Some(earlier) = earlier {
        // It may have ended already.
        let _ = earlier.remote()?.server.ask::<()>("POST", "/sign-out", &SignOut::default());
    }
    eprintln!("You are signed in as {person}. Commands are about the server {name} now. For this computer again, run: hangar use {LOCAL}");
    Ok(())
}

/// Has the person sign in with their company's account, in a browser.
fn sign_in_with(provider: &str, server: &Server, code: Option<String>, computer: String, no_browser: bool) -> Result<Session> {
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|error| anyhow!("The system has no random numbers: {error}"))?;
    let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let verifier = hex(&random);
    let listener = if no_browser || !browser::is_likely() { None } else { Some(Listener::new()?) };
    let port = listener.as_ref().map(Listener::port).transpose()?;
    let begin = BeginSignIn { challenge: hex(&Sha256::digest(&verifier)), port, code, computer };
    let GoTo { address } = server.ask("POST", "/sign-in/provider", &begin)?;
    let code = match listener {
        Some(listener) => {
            eprintln!("Sign in with {provider} in the browser. If it doesn't open, go there yourself:\n\n    {address}\n");
            if let Err(error) = browser::open(&address) {
                eprintln!("{error:#}");
            }
            listener.wait()?
        }
        None => {
            eprintln!("Sign in with {provider} in a browser, which then shows a code:\n\n    {address}\n");
            ask("Code: ", false)?.trim().to_owned()
        }
    };
    server.ask("POST", "/sign-in/provider/code", &FinishSignIn { code, verifier })
}

pub fn logout(name: Option<String>, everywhere: bool) -> Result<()> {
    let servers = Servers::load()?;
    let name = name.or(servers.in_use.clone()).context("Say which server. For those that you are signed in to, see: hangar servers")?;
    let ended = servers.get(&name)?.remote()?.server.ask::<()>("POST", "/sign-out", &SignOut { everywhere });
    if everywhere && ended.is_err() {
        return ended;
    }
    Servers::change(|servers| {
        servers.servers.retain(|server| server.name != name);
        servers.in_use.take_if(|in_use| *in_use == name);
        Ok(())
    })?;
    if let Err(error) = ended {
        eprintln!("This computer has forgotten the session, but the server may not have: {error:#}");
    }
    Ok(())
}

pub fn choose(name: &str) -> Result<()> {
    Servers::change(|servers| {
        servers.in_use = if name == LOCAL { None } else { Some(servers.get(name)?.name.clone()) };
        Ok(())
    })?;
    if std::env::var("HANGAR_SERVER").is_ok_and(|set| !set.is_empty() && set != name) {
        eprintln!("In this terminal, commands are still about what HANGAR_SERVER says");
    }
    Ok(())
}

pub fn list(given: Option<&str>, json: bool) -> Result<()> {
    let servers = Servers::load()?;
    let in_use = given.or(servers.in_use.as_deref()).unwrap_or(LOCAL).to_owned();
    let here = hangar_types::Server { name: LOCAL.to_owned(), address: None, person: None, in_use: in_use == LOCAL };
    let others = servers.servers.into_iter().map(|SignedIn { name, address, person, .. }| hangar_types::Server {
        in_use: in_use == name,
        name,
        address: Some(address),
        person: Some(person),
    });
    let all: Vec<_> = std::iter::once(here).chain(others).collect();
    if json {
        println!("{}", serde_json::to_string(&all)?);
        return Ok(());
    }
    let rows = all.into_iter().map(|server| {
        let in_use = if server.in_use { "yes" } else { "" };
        [server.name, server.address.unwrap_or_else(|| "this computer".into()), server.person.unwrap_or_default(), in_use.into()]
    });
    print_table(["NAME", "ADDRESS", "USER", "IN USE"], rows.collect());
    Ok(())
}

pub fn change_password(given: Option<&str>) -> Result<()> {
    let remote = remote(given)?;
    let old = ask("Old password: ", true)?;
    remote.ask::<()>("PUT", "/me/password", &ChangePassword { old, new: new_password()? })?;
    eprintln!("Your password on the server {} is changed. You are signed out everywhere else", remote.name);
    Ok(())
}

fn new_password() -> Result<String> {
    let new = ask("New password, of 15 characters or more: ", true)?;
    if std::io::stdin().is_terminal() && ask("The same again: ", true)? != new {
        bail!("These are two different passwords. Nothing was changed");
    }
    Ok(new)
}

/// A line that the person types, or the next one of the input.
fn ask(question: &str, is_secret: bool) -> Result<String> {
    let input = std::io::stdin();
    let is_terminal = input.is_terminal();
    let mut before = None;
    if is_terminal {
        eprint!("{question}");
        std::io::stderr().flush()?;
        if is_secret {
            let settings = tcgetattr(&input)?;
            let mut hidden = settings.clone();
            hidden.local_flags.remove(LocalFlags::ECHO);
            hidden.local_flags.insert(LocalFlags::ECHONL);
            tcsetattr(&input, SetArg::TCSAFLUSH, &hidden)?;
            before = Some(settings);
        }
    }
    let mut line = String::new();
    let read = match before {
        Some(before) => {
            // Otherwise the terminal would go on hiding what is typed.
            let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
            let handle = signals.handle();
            let settings = before.clone();
            let waiting = thread::spawn(move || {
                if let Some(signal) = signals.forever().next() {
                    let _ = tcsetattr(std::io::stdin(), SetArg::TCSANOW, &settings);
                    std::process::exit(128 + signal);
                }
            });
            let read = input.read_line(&mut line);
            handle.close();
            let _ = waiting.join();
            tcsetattr(&input, SetArg::TCSAFLUSH, &before)?;
            read
        }
        None => input.read_line(&mut line),
    };
    if read? == 0 {
        bail!("There is no more input");
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}
