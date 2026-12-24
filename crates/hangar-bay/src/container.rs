//! Bays that are privileged Docker containers.
//!
//! The container itself holds only the agent, which starts the system in the volume
//! `hangar-bay-NAME-ID-SYSTEM`. The volume `hangar-bay-NAME-ID-data` has what is kept when that is replaced. So the
//! container can be made again at any start, which is how a bay gets a newer agent.

use std::io::{BufRead as _, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Boot, Message, SHARED, Shared};
use nix::unistd::getuid;

use crate::agent::Agent;
use crate::{Carrier, Connection, Files, Progress, Runner, Settings, docker, short_hash, template};

/// On a bay's container and volumes, with [`Settings::unique_name`].
const LABEL: &str = "dev.hangar.bay";

/// On a bay's container, with the ID of the agent in it.
const AGENT_LABEL: &str = "dev.hangar.agent";

/// On a bay's container, with [`Settings::system`].
const SYSTEM_LABEL: &str = "dev.hangar.system";

/// On a bay's container, with what names the folders that it shares.
const SHARED_LABEL: &str = "dev.hangar.shared";

/// How long a bay may take to start. One that ends is noticed at once, so this is only for one that hangs, and has to be
/// enough for a computer that is busy.
const TIME_TO_START: Duration = Duration::from_secs(120);

/// How long Docker isn't asked again once it didn't answer.
const TIME_TO_ASK_AGAIN: Duration = Duration::from_secs(5);

/// Where [`template::FINISH`] puts the template's homes.
const DATA: &str = "/.hangar/data";

/// Between [`template::CHECK`] and [`template::FINISH`]: copies the image that this runs in to the bay's volume.
const COPY: &str = "
cp -a --one-file-system / /.hangar/system/
cd /.hangar/system
rmdir .hangar/system .hangar/data .hangar
";

/// The bay's name wouldn't do, as all people on a computer share its Docker.
fn container(settings: &Settings) -> String {
    format!("hangar-bay-{}", settings.unique_name())
}

/// The volume with the bay's system.
fn system(settings: &Settings) -> String {
    format!("{}-{}", container(settings), settings.system)
}

/// The volume with what is kept when the system is replaced.
fn data(settings: &Settings) -> String {
    format!("{}-data", container(settings))
}

/// Runs them.
pub struct Docker;

impl Runner for Docker {
    fn create(&self, settings: &Settings, _: Files, progress: Progress) -> Result<()> {
        copy(settings, Some(&data(settings)), progress).inspect_err(|_| drop(self.remove(settings)))
    }

    fn make_system(&self, settings: &Settings, _: Files, progress: Progress) -> Result<()> {
        copy(settings, None, progress).inspect_err(|_| drop(self.remove_system(settings)))
    }

    /// Also removes the container if it is made for this system.
    fn remove_system(&self, settings: &Settings) -> Result<()> {
        if let Some(state) = state(settings)?.filter(|state| state.system == settings.system) {
            remove_container(settings, &state)?;
        }
        docker::run(["volume", "rm", "--force", &system(settings)]).map(drop)
    }

    fn boot(&self, settings: &Settings) -> Result<Connection> {
        let agent = Agent::find(&settings.architecture)?;
        start(settings, &agent, state(settings)?)?;
        match wait_for_connection(settings, &agent)? {
            Some(connection) => Ok(connection),
            None => bail!(no_start(settings)?),
        }
    }

    fn connect(&self, settings: &Settings) -> Result<Option<Connection>> {
        let agent = Agent::find(&settings.architecture)?;
        if let Some(connection) = try_connect(settings, &agent)? {
            return Ok(Some(connection));
        }
        match state(settings)? {
            Some(state) if state.is_running && state.agent != agent.id => give_agent(settings, &agent)?,
            Some(state) if state.is_running => {}
            _ => return Ok(None),
        }
        wait_for_connection(settings, &agent)
    }

    fn stop(&self, settings: &Settings) -> Result<()> {
        if state(settings)?.is_some_and(|state| state.is_running) {
            docker::run(["stop", &container(settings)])?;
        }
        Ok(())
    }

    fn remove(&self, settings: &Settings) -> Result<()> {
        if let Some(state) = state(settings)? {
            remove_container(settings, &state)?;
        }
        // Of a rebuilding that was interrupted, there may be another system.
        let filter = format!("label={LABEL}={}", settings.unique_name());
        let volumes = docker::run(["volume", "ls", "--quiet", "--filter", &filter])?;
        if !volumes.is_empty() {
            docker::run(["volume", "rm", "--force"].into_iter().chain(volumes.lines()))?;
        }
        Ok(())
    }
}

/// Docker's name for the template's image, which it has afterwards.
fn image(template: &str, progress: Progress) -> Result<String> {
    let Some(dockerfile) = template::built_in(template) else {
        if !docker::succeeds(["image", "inspect", template])? {
            progress(&format!("Downloading {template}"));
            docker::run(["pull", "--quiet", template])?;
        }
        return Ok(template.to_owned());
    };
    let image = format!("hangar/template-{template}:{}", short_hash(dockerfile));
    if !docker::succeeds(["image", "inspect", &image])? {
        progress(&format!("Preparing the {template} template. This takes a minute, the first time"));
        let built = docker::run_with_input(["build", "--quiet", "--tag", &image, "-"], dockerfile.as_bytes());
        // Of several that build it at the same time, Docker lets one name it.
        if built.is_err() && !docker::succeeds(["image", "inspect", &image])? {
            built.with_context(|| format!("Couldn't build the {template} template"))?;
        }
    }
    Ok(image)
}

/// Copies the template to the volume of the system, and the homes in it to the volume `data`. Without that, they go to one
/// that Docker deletes.
fn copy(settings: &Settings, data: Option<&str>, progress: Progress) -> Result<()> {
    let image = &image(&settings.template, progress)?;
    progress("Copying the system");
    let label = format!("{LABEL}={}", settings.unique_name());
    let system = system(settings);
    for volume in [Some(system.as_str()), data].into_iter().flatten() {
        docker::run(["volume", "create", "--label", &label, volume])?;
    }
    let variables: Option<Vec<String>> =
        serde_json::from_str(&docker::run(["image", "inspect", "--format", "{{json .Config.Env}}", image])?)?;
    let system = format!("{system}:/.hangar/system");
    let data = data.map_or(DATA.to_owned(), |volume| format!("{volume}:{DATA}"));
    let mut arguments = vec!["run", "--rm", "--user", "0:0", "--network", "none", "--entrypoint", "/bin/sh"];
    let script = [template::CHECK, COPY, template::FINISH, &template::keep_variables(&variables.unwrap_or_default())].concat();
    arguments.extend(["--volume", &system, "--volume", &data, image, "-c", &script]);
    docker::run(arguments).context("Couldn't copy the template")?;
    Ok(())
}

/// The bays that run, those of other people included, by [`Settings::unique_name`].
pub fn running() -> Result<Vec<String>> {
    let format = format!("{{{{.Label {LABEL:?}}}}}");
    let names = docker::run(["ps", "--filter", &format!("label={LABEL}"), "--format", &format])?;
    Ok(names.lines().map(str::to_owned).collect())
}

/// The container and its image, which no other has.
fn remove_container(settings: &Settings, state: &State) -> Result<()> {
    docker::run(["rm", "--force", &container(settings)])?;
    // The person may have deleted it already.
    let _ = docker::run(["image", "rm", &state.image]);
    Ok(())
}

struct State {
    is_running: bool,
    /// The ID of the agent that it was made with.
    agent: String,
    /// The system that it was made for.
    system: String,
    /// Names the folders that it shares.
    shared: String,
    image: String,
}

/// None if the bay has no container, as before its first start.
fn state(settings: &Settings) -> Result<Option<State>> {
    let format = format!(
        "{{{{.State.Running}}}} {{{{index .Config.Labels {AGENT_LABEL:?}}}}} {{{{index .Config.Labels {SYSTEM_LABEL:?}}}}} \
         {{{{index .Config.Labels {SHARED_LABEL:?}}}}} {{{{.Image}}}}"
    );
    let filter = format!("name=^/{}$", container(settings));
    let id = docker::run(["ps", "--all", "--quiet", "--filter", &filter])?;
    if id.is_empty() {
        return Ok(None);
    }
    let text = docker::run(["container", "inspect", "--format", &format, &id])?;
    let [is_running, agent, system, shared, image] = text.split(' ').collect::<Vec<_>>()[..] else {
        bail!("Docker's answer can't be read: {text}")
    };
    let [agent, system, shared, image] = [agent, system, shared, image].map(str::to_owned);
    Ok(Some(State { is_running: is_running == "true", agent, system, shared, image }))
}

/// Tells which bays run, and again each time that one starts or ends. None is told while Docker can't be asked.
pub fn watch(tell: impl Fn(Option<Vec<String>>)) {
    let label = format!("label={LABEL}");
    // Those of the last seconds too, for what happens until Docker listens.
    let arguments = ["events", "--since", "5s", "--filter", "type=container", "--filter", &label];
    let arguments = arguments.into_iter().chain(["--filter", "event=start", "--filter", "event=die", "--format", "{{.Action}}"]);
    loop {
        if let Ok(mut events) = docker::follow(arguments.clone()) {
            tell(running().ok());
            for _ in events.stdout.take().into_iter().flat_map(|lines| BufReader::new(lines).lines()) {
                tell(running().ok());
            }
            drop(events.stdin.take());
            let _ = events.wait();
        }
        tell(running().ok());
        thread::sleep(TIME_TO_ASK_AGAIN);
    }
}

/// None if the bay ends before it answers.
fn wait_for_connection(settings: &Settings, agent: &Agent) -> Result<Option<Connection>> {
    let start = Instant::now();
    loop {
        if let Some(connection) = try_connect(settings, agent)? {
            return Ok(Some(connection));
        }
        if !state(settings)?.is_some_and(|state| state.is_running) {
            return Ok(None);
        }
        if start.elapsed() > TIME_TO_START {
            bail!(no_start(settings)?);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn no_start(settings: &Settings) -> Result<String> {
    let log = docker::command(["logs", "--tail", "20", &container(settings)]).output()?;
    Ok(format!("The bay {} didn't start. {}", settings.name, String::from_utf8_lossy(&log.stderr).trim()))
}

/// The architecture of Docker's computer, as Rust names it.
pub fn architecture() -> Result<String> {
    let name = docker::run(["version", "--format", "{{.Server.Arch}}"])?;
    Ok(match name.as_str() {
        "amd64" => "x86_64".to_owned(),
        "arm64" => "aarch64".to_owned(),
        _ => name,
    })
}

/// None if the bay doesn't run, or doesn't have this agent.
fn try_connect(settings: &Settings, agent: &Agent) -> Result<Option<Connection>> {
    let mut process = docker::command(["exec", "--interactive", &container(settings), &agent.path(), "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // So that Ctrl+C reaches only the command, which decides what it means.
        .process_group(0)
        .spawn()
        .map_err(docker::not_started)?;
    let writer = Box::new(process.stdin.take().context("No input")?);
    let mut reader: Box<dyn Read + Send> = Box::new(BufReader::new(process.stdout.take().context("No output")?));
    let answer = Message::read(&mut reader);
    let connection = Connection { reader, writer, carrier: Carrier::Process(process) };
    // Without the agent, there may be a message of Docker's instead.
    Ok(matches!(answer, Ok(Some(Message::Ready))).then_some(connection))
}

fn start(settings: &Settings, agent: &Agent, state: Option<State>) -> Result<()> {
    let shared = settings.shared_now()?;
    let named = short_hash(serde_json::to_vec(&shared)?);
    match state {
        Some(state) if state.agent == agent.id && state.system == settings.system && state.shared == named => {}
        state => {
            if let Some(state) = state {
                remove_container(settings, &state)?;
            }
            make(settings, agent, shared, &named)?;
        }
    }
    docker::run(["start", &container(settings)])?;
    Ok(())
}

fn make(settings: &Settings, agent: &Agent, shared: Vec<Shared>, named: &str) -> Result<()> {
    let (system, data) = (system(settings), data(settings));
    for volume in [&system, &data] {
        if !docker::succeeds(["volume", "inspect", volume])? {
            bail!("The bay's files are gone: Docker has no volume {volume}");
        }
    }
    // It has no name, so bays that start at the same time don't meet over one.
    let image = docker::run_with_input(["import", "-"], &archive(&agent.program)?)?;
    let mounts: Vec<_> = shared.iter().enumerate().map(|(number, shared)| mount(number, shared)).collect();
    let boot = Boot { shared, owner: getuid().as_raw(), ..Boot::new(&settings.name, agent.path(), settings.user.clone()) };
    let options = [
        "create",
        "--name",
        &container(settings),
        "--label",
        &format!("{LABEL}={}", settings.unique_name()),
        "--label",
        &format!("{AGENT_LABEL}={}", agent.id),
        "--label",
        &format!("{SYSTEM_LABEL}={}", settings.system),
        "--label",
        &format!("{SHARED_LABEL}={named}"),
        "--hostname",
        &settings.name,
        "--privileged",
        "--cgroupns",
        "private",
        // What systemd takes as a request to shut down.
        "--stop-signal",
        "SIGRTMIN+3",
        "--stop-timeout",
        "30",
        "--volume",
        &format!("{system}:/system"),
        "--volume",
        &format!("{data}:/data"),
    ];
    let boot = serde_json::to_string(&boot)?;
    let mounts = mounts.iter().flat_map(|mount| ["--mount", mount]);
    let created = docker::run(options.into_iter().chain(mounts).chain([image.as_str(), "/hangar-agent", "boot", &boot]));
    if created.is_err() {
        let _ = docker::run(["image", "rm", &image]);
    }
    created.map(drop)
}

/// Docker reads it as a line of CSV.
fn mount(number: usize, shared: &Shared) -> String {
    let read_only = if shared.read_only { ",readonly" } else { "" };
    format!("type=bind,\"source={}\",target={SHARED}/{number}{read_only}", shared.folder.replace('"', "\"\""))
}

/// The files of the agent's image.
fn archive(program: &[u8]) -> Result<Vec<u8>> {
    let mut header = tar::Header::new_gnu();
    header.set_size(program.len() as u64);
    header.set_mode(0o755);
    let mut archive = tar::Builder::new(vec![]);
    archive.append_data(&mut header, "hangar-agent", program)?;
    Ok(archive.into_inner()?)
}

/// Puts the agent into a bay that another build of Hangar started.
fn give_agent(settings: &Settings, agent: &Agent) -> Result<()> {
    let path = agent.path();
    let script = format!("cat > {path}.$$ && chmod 755 {path}.$$ && mv {path}.$$ {path}");
    docker::run_with_input(["exec", "--interactive", &container(settings), "/bin/sh", "-c", &script], &agent.program)
        .context("Couldn't update the bay's agent")?;
    Ok(())
}
