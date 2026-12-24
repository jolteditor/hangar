//! Serves one connection of the `hangar` command.

use std::fs::{self, File};
use std::io::{self, BufReader, PipeReader, Read, Stdin, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Message, Reply, Request, Run, Signal};
use nix::sys::signal::Signal as SystemSignal;

use crate::enter::Launch;
use crate::program::{self, exit_code, read_output, unit_name};
use crate::terminal;

/// How long a program has to end by itself once the connection is gone.
const TIME_TO_END: Duration = Duration::from_secs(5);

/// How long the box's system may take to start.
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
        Request::Run(run) => serve_program(run, input, &output),
        Request::Terminal(request) => terminal::attach(request, input, &output),
        Request::Terminals => send(&output, &Message::Reply(Reply::Terminals(terminal::list()?))),
        Request::CloseTerminal(name) => terminal::close(&name).and_then(|()| send(&output, &Message::Reply(Reply::Done))),
    });
    if let Err(error) = result {
        // Lost if the connection is.
        let _ = send(&output, &Message::Reply(Reply::Failed(format!("{error:#}"))));
    }
    Ok(())
}

pub fn send(output: &Mutex<File>, message: &Message) -> Result<()> {
    Ok(message.write(&mut *output.lock().unwrap())?)
}

/// Waits until the box's services have started, as someone who logs in to a computer would.
fn wait_for_boot() -> Result<()> {
    let booted = Path::new("/run/hangar/booted");
    if booted.exists() {
        return Ok(());
    }
    while !Path::new("/run/systemd/private").exists() {
        thread::sleep(Duration::from_millis(20));
    }
    // It fails if some service did, which the person may want to look into, in the box.
    Command::new("timeout")
        .args([TIME_TO_BOOT, "systemctl", "is-system-running", "--wait"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("Couldn't run systemctl")?;
    Ok(fs::write(booted, "")?)
}

fn serve_program(run: Run, input: BufReader<Stdin>, output: &Output) -> Result<()> {
    let unit = format!("{}.scope", unit_name("run"));
    let launch = Launch { command: run.command, folder: run.folder, variables: run.variables, terminal: run.size.is_some() };
    let mut command = program::command(&launch, Some(&unit))?;

    let (mut child, to_program, from_program, terminal);
    if let Some(size) = run.size {
        let (started, controller) = program::spawn_in_terminal(command, size)?;
        child = started;
        to_program = controller.try_clone()?;
        from_program = vec![(controller.try_clone()?, Message::Output as fn(Vec<u8>) -> Message)];
        terminal = Some(controller);
    } else {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
        child = command.spawn().context("Couldn't start the program")?;
        to_program = File::from(OwnedFd::from(child.stdin.take().context("No input")?));
        from_program = vec![
            (File::from(OwnedFd::from(child.stdout.take().context("No output")?)), Message::Output as fn(Vec<u8>) -> Message),
            (File::from(OwnedFd::from(child.stderr.take().context("No error output")?)), Message::ErrorOutput),
        ];
        terminal = None;
    }
    send(output, &Message::Reply(Reply::Started { terminal: None }))?;

    let id = child.id();
    let to_program = pass_input(to_program, output.clone());
    thread::spawn(move || {
        serve_messages(input, id, to_program, terminal);
        end(&unit);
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
    send(output, &Message::Exit(exit_code(status)))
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

/// Ends the program and all that it started, as nobody is connected to it anymore.
fn end(unit: &str) {
    let kill = |signal: &str| {
        let _ = Command::new("systemctl").args(["kill", "--signal", signal, unit]).stderr(Stdio::null()).status();
    };
    kill("SIGTERM");
    thread::sleep(TIME_TO_END);
    kill("SIGKILL");
}
