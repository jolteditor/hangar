//! Boxes that are privileged Docker containers.
//!
//! The container itself holds only the agent, which starts the system in the volume
//! `hangar-box-NAME-system`. The volume `hangar-box-NAME-data` has what is kept when that is replaced. So the
//! container can be made again at any start, which is how a box gets a newer agent.

use std::io::{BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Boot, Message};

use crate::agent::Agent;
use crate::{Carrier, Connection, Progress, Settings, docker, short_hash, template};

/// On a box's container and volumes, with its name.
const LABEL: &str = "dev.hangar.box";

/// On a box's container, with the ID of the agent in it.
const AGENT_LABEL: &str = "dev.hangar.agent";

/// How long a box may take to start.
const TIME_TO_START: Duration = Duration::from_secs(30);

/// Between [`template::CHECK`] and [`template::FINISH`]: copies the image that this runs in to the box's volume.
const COPY: &str = "
cp -a --one-file-system / /.hangar/system/
cd /.hangar/system
rmdir .hangar/system .hangar/data .hangar
";

fn container(name: &str) -> String {
    format!("hangar-box-{name}")
}

fn volumes(name: &str) -> [String; 2] {
    ["system", "data"].map(|part| format!("hangar-box-{name}-{part}"))
}

pub fn create(settings: &Settings, progress: Progress) -> Result<()> {
    let image = image(&settings.template, progress)?;
    let volumes = volumes(&settings.name);
    for volume in &volumes {
        if docker::succeeds(["volume", "inspect", volume])? {
            bail!(
                "Docker already has a volume {volume}, which may be of an earlier box. To delete it with its files: docker volume rm {volume}"
            );
        }
    }
    progress("Copying the system");
    let result = copy(settings, &image, &volumes);
    if result.is_err() {
        let _ = docker::run(["volume", "rm", "--force", &volumes[0], &volumes[1]]);
    }
    result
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

fn copy(settings: &Settings, image: &str, [system, data]: &[String; 2]) -> Result<()> {
    let label = format!("{LABEL}={}", settings.name);
    for volume in [system, data] {
        docker::run(["volume", "create", "--label", &label, volume])?;
    }
    let variables: Option<Vec<String>> =
        serde_json::from_str(&docker::run(["image", "inspect", "--format", "{{json .Config.Env}}", image])?)?;
    let (system, data) = (format!("{system}:/.hangar/system"), format!("{data}:/.hangar/data"));
    let mut arguments = vec!["run", "--rm", "--user", "0:0", "--network", "none", "--entrypoint", "/bin/sh"];
    let script = [template::CHECK, COPY, template::FINISH, &template::keep_variables(&variables.unwrap_or_default())].concat();
    arguments.extend(["--volume", &system, "--volume", &data, image, "-c", &script]);
    docker::run(arguments).context("Couldn't copy the template")?;
    Ok(())
}

/// The names of the boxes that run.
pub fn running() -> Result<Vec<String>> {
    let format = format!("{{{{.Label {LABEL:?}}}}}");
    let names = docker::run(["ps", "--filter", &format!("label={LABEL}"), "--format", &format])?;
    Ok(names.lines().map(str::to_owned).collect())
}

pub fn stop(name: &str) -> Result<()> {
    if state(name)?.is_some_and(|state| state.is_running) {
        docker::run(["stop", &container(name)])?;
    }
    Ok(())
}

pub fn remove(name: &str) -> Result<()> {
    if let Some(state) = state(name)? {
        remove_container(name, &state)?;
    }
    let [system, data] = volumes(name);
    docker::run(["volume", "rm", "--force", &system, &data])?;
    Ok(())
}

/// The container and its image, which no other has.
fn remove_container(name: &str, state: &State) -> Result<()> {
    docker::run(["rm", "--force", &container(name)])?;
    // The person may have deleted it already.
    let _ = docker::run(["image", "rm", &state.image]);
    Ok(())
}

struct State {
    is_running: bool,
    /// The ID of the agent that it was made with.
    agent: String,
    image: String,
}

/// None if the box has no container, as before its first start.
fn state(name: &str) -> Result<Option<State>> {
    let format = format!("{{{{.State.Running}}}} {{{{index .Config.Labels {AGENT_LABEL:?}}}}} {{{{.Image}}}}");
    let filter = format!("name=^/{}$", container(name));
    let id = docker::run(["ps", "--all", "--quiet", "--filter", &filter])?;
    if id.is_empty() {
        return Ok(None);
    }
    let text = docker::run(["container", "inspect", "--format", &format, &id])?;
    let [is_running, agent, image] = text.split(' ').collect::<Vec<_>>()[..] else { bail!("Docker's answer can't be read: {text}") };
    Ok(Some(State { is_running: is_running == "true", agent: agent.to_owned(), image: image.to_owned() }))
}

pub fn connect(settings: &Settings, progress: Progress) -> Result<Connection> {
    let agent = Agent::find(&settings.architecture)?;
    // Nearly always the box runs and has the agent.
    if let Some(connection) = try_connect(&settings.name, &agent)? {
        return Ok(connection);
    }
    match state(&settings.name)? {
        Some(state) if state.is_running => {
            if state.agent != agent.id {
                give_agent(&settings.name, &agent)?;
            }
        }
        state => {
            progress(&format!("Starting the box {}", settings.name));
            start(settings, &agent, state)?;
        }
    }
    let start = Instant::now();
    loop {
        if let Some(connection) = try_connect(&settings.name, &agent)? {
            return Ok(connection);
        }
        let is_running = state(&settings.name)?.is_some_and(|state| state.is_running);
        if !is_running || start.elapsed() > TIME_TO_START {
            let log = docker::command(["logs", "--tail", "20", &container(&settings.name)]).output()?;
            bail!("The box {} didn't start. {}", settings.name, String::from_utf8_lossy(&log.stderr).trim());
        }
        thread::sleep(Duration::from_millis(50));
    }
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

/// None if the box doesn't run, or doesn't have this agent.
fn try_connect(name: &str, agent: &Agent) -> Result<Option<Connection>> {
    let mut process = docker::command(["exec", "--interactive", &container(name), &agent.path(), "serve"])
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
    match state {
        Some(state) if state.agent == agent.id => {}
        state => {
            if let Some(state) = state {
                remove_container(&settings.name, &state)?;
            }
            make(settings, agent)?;
        }
    }
    docker::run(["start", &container(&settings.name)])?;
    Ok(())
}

fn make(settings: &Settings, agent: &Agent) -> Result<()> {
    let [system, data] = volumes(&settings.name);
    for volume in [&system, &data] {
        if !docker::succeeds(["volume", "inspect", volume])? {
            bail!("The box's files are gone: Docker has no volume {volume}");
        }
    }
    // It has no name, so boxes that start at the same time don't meet over one.
    let image = docker::run_with_input(["import", "-"], &archive(&agent.program)?)?;
    let boot = Boot { host_name: settings.name.clone(), agent_path: agent.path(), user: settings.user.clone(), name_server: None };
    let created = docker::run([
        "create",
        "--name",
        &container(&settings.name),
        "--label",
        &format!("{LABEL}={}", settings.name),
        "--label",
        &format!("{AGENT_LABEL}={}", agent.id),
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
        &image,
        "/hangar-agent",
        "boot",
        &serde_json::to_string(&boot)?,
    ]);
    if created.is_err() {
        let _ = docker::run(["image", "rm", &image]);
    }
    created.map(drop)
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

/// Puts the agent into a box that another build of Hangar started.
fn give_agent(name: &str, agent: &Agent) -> Result<()> {
    let path = agent.path();
    let script = format!("cat > {path}.$$ && chmod 755 {path}.$$ && mv {path}.$$ {path}");
    docker::run_with_input(["exec", "--interactive", &container(name), "/bin/sh", "-c", &script], &agent.program)
        .context("Couldn't update the box's agent")?;
    Ok(())
}
