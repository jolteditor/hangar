//! Serves one connection of the `hangar` command.

use std::fs::{self, File};
use std::io::{self, BufReader, PipeReader, Read, Stdin, Write};
use std::net::TcpStream;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Links, Message, Reply, Request, Run, Signal, Size};
use nix::sys::signal::Signal as SystemSignal;

use crate::enter::{Launch, Task};
use crate::program::{self, exit_code, read_output};
use crate::{environment, machine, terminal, usage};

/// How long a program has to end by itself once the connection is gone.
const TIME_TO_END: Duration = Duration::from_secs(5);

/// How long it may take until systemd runs, on a computer that is busy.
const TIME_FOR_SYSTEMD: Duration = Duration::from_secs(120);

/// How long the bay's services may take to start then, in seconds. The bay can be used without those that take longer.
const TIME_TO_BOOT: &str = "30";

type Output = Arc<Mutex<File>>;

pub fn serve() -> Result<()> {
    let mut input = BufReader::new(io::stdin());
    // Not `Stdout`, which looks for line ends in what it is given.
    let output: Output = Arc::new(Mutex::new(File::from(io::stdout().as_fd().try_clone_to_owned()?)));
    send(&output, &Message::Ready)?;
    let request = match Message::read(&mut input)? {
        Some(Message::Request(request)) => request,
        Some(_) => bail!("Expected a request"),
        None => return Ok(()),
    };
    let result = wait_for_boot().and_then(|()| match request {
        Request::Install(_) => bail!("This is a bay already"),
        Request::PowerOff => {
            reply(&output, Reply::Done)?;
            machine::power_off_system()
        }
        Request::Run(run) => {
            let terminal = run.size.is_some();
            let Run { environment, command, folder, variables, size } = run;
            serve_program(Launch { environment, task: Task::Program(command), folder, variables, terminal }, size, input, &output)
        }
        Request::Copy { environment, files } => {
            let task = Task::Copy(files);
            let launch = Launch { environment: Some(environment), task, folder: None, variables: vec![], terminal: false };
            serve_program(launch, None, input, &output)
        }
        Request::Terminal(request) => terminal::attach(request, input, &output),
        Request::Terminals { environment } => reply(&output, Reply::Terminals(terminal::list(environment.as_deref())?)),
        Request::CloseTerminal { environment, name } => {
            terminal::close(environment.as_deref(), &name)?;
            reply(&output, Reply::Done)
        }
        Request::Forward { environment } => forward(environment, input, &output),
        Request::Environments => reply(&output, Reply::Environments(environment::list()?)),
        Request::WatchEnvironments => {
            environment::watch(input.into_inner(), |environments| reply(&output, Reply::Environments(environments)))
        }
        Request::Used => reply(&output, usage::used()?),
        Request::Clean { images } => {
            let before = usage::of_data();
            let left_out = environment::clean(images, &mut progress(&output))?;
            reply(&output, Reply::Cleaned { freed: before.saturating_sub(usage::of_data()), left_out })
        }
        Request::Sync => {
            nix::unistd::sync();
            reply(&output, Reply::Done)
        }
        Request::Suspend => {
            machine::prepare_to_suspend()?;
            reply(&output, Reply::Done)
        }
        Request::Resumed { time } => {
            machine::set_clock(time)?;
            reply(&output, Reply::Done)
        }
        Request::WatchUsage => usage::watch(input.into_inner(), |bay, environments| reply(&output, Reply::Usage { bay, environments })),
        Request::CreateEnvironment { name, folder } => {
            environment::create(&name, &folder, &mut progress(&output))?;
            reply(&output, Reply::Done)
        }
        Request::ChangeEnvironment { name, change } => {
            environment::change(&name, change, &mut progress(&output))?;
            reply(&output, Reply::Done)
        }
        Request::LimitEnvironment { name, limits } => {
            environment::limit(&name, limits)?;
            reply(&output, Reply::Done)
        }
    });
    if let Err(error) = result {
        // Lost if the connection is.
        let _ = reply(&output, Reply::Failed(format!("{error:#}")));
    }
    Ok(())
}

pub fn send(output: &Mutex<File>, message: &Message) -> Result<()> {
    Ok(message.write(&mut *output.lock().unwrap())?)
}

pub fn reply(output: &Mutex<File>, reply: Reply) -> Result<()> {
    send(output, &Message::Reply(reply))
}

/// Waits until the bay's services have started, as someone who logs in to a computer would.
fn wait_for_boot() -> Result<()> {
    let booted = Path::new("/run/hangar/booted");
    if booted.exists() {
        return Ok(());
    }
    let start = Instant::now();
    while !Path::new("/run/systemd/private").exists() {
        if start.elapsed() > TIME_FOR_SYSTEMD {
            bail!("The bay's system doesn't start: systemd doesn't run");
        }
        thread::sleep(Duration::from_millis(20));
    }
    // It fails if some service did, which the person may want to look into, in the bay.
    Command::new("timeout")
        .args([TIME_TO_BOOT, "systemctl", "is-system-running", "--wait"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("Couldn't run systemctl")?;
    Ok(fs::write(booted, "")?)
}

/// Tells the client what it waits for.
pub fn progress(output: &Mutex<File>) -> impl FnMut(&str) -> Result<()> {
    |text| reply(output, Reply::Progress(text.to_owned()))
}

/// In a terminal if it has a size.
fn serve_program(launch: Launch, size: Option<Size>, input: BufReader<Stdin>, output: &Output) -> Result<()> {
    if let Some(environment) = &launch.environment {
        environment::start(environment, &mut progress(output))?;
    }
    let (mut command, group) = program::command(&launch)?;

    let (mut child, to_program, from_program, terminal);
    if let Some(size) = size {
        let (started, controller) = program::spawn_in_terminal(command, &launch, Some(&group), size)?;
        child = started;
        to_program = controller.try_clone()?;
        from_program = vec![(controller.try_clone()?, Message::Output as fn(Vec<u8>) -> Message)];
        terminal = Some(controller);
    } else {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
        child = program::spawn(command, &launch, Some(&group))?;
        to_program = File::from(OwnedFd::from(child.stdin.take().context("No input")?));
        from_program = vec![
            (File::from(OwnedFd::from(child.stdout.take().context("No output")?)), Message::Output as fn(Vec<u8>) -> Message),
            (File::from(OwnedFd::from(child.stderr.take().context("No error output")?)), Message::ErrorOutput),
        ];
        terminal = None;
    }
    reply(output, Reply::Started { terminal: None })?;

    let id = child.id();
    let to_program = pass_input(to_program, output.clone());
    let ending_group = group.clone();
    thread::spawn(move || {
        serve_messages(input, id, to_program, terminal);
        // Nobody is connected to it any more.
        ending_group.signal(SystemSignal::SIGTERM as i32);
        thread::sleep(TIME_TO_END);
        ending_group.kill();
    });

    let (ended, ending) = io::pipe()?;
    let readers: Vec<_> = from_program
        .into_iter()
        .map(|(stream, message)| {
            let (output, ended): (Output, PipeReader) = (output.clone(), ended.try_clone()?);
            Ok(thread::spawn(move || {
                // It fails when the connection is gone, on which the program is ended.
                let _ = read_output(stream, &ended, |bytes| message(bytes.to_vec()).write(&mut *output.lock().unwrap()));
            }))
        })
        .collect::<io::Result<_>>()?;
    let status = child.wait()?;
    drop(ending);
    for reader in readers {
        let _ = reader.join();
    }
    group.remove();
    send(output, &Message::Exit(exit_code(status)))
}

/// Carries connections to ports of the environment.
fn forward(environment: String, input: BufReader<Stdin>, output: &Output) -> Result<()> {
    environment::start(&environment, &mut progress(output))?;
    reply(output, Reply::Started { terminal: None })?;
    let links = Links::new(Box::new(output.lock().unwrap().try_clone()?));
    // Runs in a thread for each. The environment may have been started anew since the last.
    let connect = move |port| -> std::result::Result<TcpStream, String> {
        environment::enter_network(&environment).map_err(|error| format!("{error:#}"))?;
        TcpStream::connect(("127.0.0.1", port))
            .or_else(|_| TcpStream::connect(("::1", port)))
            .map_err(|_| format!("Nothing answers at port {port} of the environment {environment}"))
    };
    links.serve(input, connect, |_| ());
    Ok(())
}

/// Passes what it is sent on to the program, without making the sender wait.
fn pass_input(mut to: File, output: Output) -> mpsc::Sender<Vec<u8>> {
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        for bytes in receiver {
            // Input that the program no longer reads is dropped.
            let _ = to.write_all(&bytes);
            let _ = send(&output, &Message::Taken(bytes.len() as u32));
        }
    });
    sender
}

/// Returns once the connection is gone.
fn serve_messages(mut input: impl Read, program: u32, to_program: mpsc::Sender<Vec<u8>>, terminal: Option<File>) {
    let mut to_program = Some(to_program);
    while let Ok(Some(message)) = Message::read(&mut input) {
        match (message, &terminal) {
            (Message::Input(bytes), _) => {
                if let Some(to_program) = &to_program {
                    let _ = to_program.send(bytes);
                }
            }
            (Message::InputEnd, None) => to_program = None,
            (Message::Signal(signal), _) => program::signal(program, system_signal(signal)),
            (Message::Resize(size), Some(terminal)) => program::resize(terminal, size),
            _ => {}
        }
    }
}

fn system_signal(signal: Signal) -> SystemSignal {
    match signal {
        Signal::Hangup => SystemSignal::SIGHUP,
        Signal::Interrupt => SystemSignal::SIGINT,
        Signal::Quit => SystemSignal::SIGQUIT,
        Signal::Terminate => SystemSignal::SIGTERM,
    }
}
