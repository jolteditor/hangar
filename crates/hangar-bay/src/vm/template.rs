//! Makes the disks that bays are copied from. A machine does it itself, as macOS can't write its file system.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Install, Request, Start};

use super::registry::Image;
use super::{Machines, connection, disk, end, machine};
use crate::agent::Agent;
use crate::template::{CHECK, FINISH, built_in, keep_variables, read};
use crate::{Connection, Progress, Size, short_hash};

/// The image's layers, as the machine's third disk.
const LAYERS: &str = "layers";

/// Part of the templates' names. To be raised when they are made in another way.
const REVISION: u32 = 1;

/// What the machine that makes them has. A pod that does so is allowed not much more.
const MEMORY: u64 = 2 << 30;

/// After this long, a template that nobody has used is deleted when there is another.
const TIME_TO_KEEP: Duration = Duration::from_secs(30 * 24 * 3600);

/// How long the machine may take to be ready.
const TIME_TO_START: Duration = Duration::from_secs(120);

impl Machines {
    /// The folder of the template's disks, which are made if there are none.
    pub fn template(&self, name: &str, progress: Progress) -> Result<PathBuf> {
        let architecture = std::env::consts::ARCH;
        let (image_name, scripts, mut image, id) = match built_in(name) {
            Some(dockerfile) => {
                let (image, scripts) = read(dockerfile);
                (image, scripts, None, format!("{name}-{}", short_hash(format!("{REVISION} {architecture} {dockerfile}"))))
            }
            None => {
                let image = Image::find(name, architecture)?;
                let id = format!("image-{}", short_hash(format!("{REVISION} {}", image.digest)));
                (name, vec![], Some(image), id)
            }
        };
        let folder = self.templates.join(&id);
        if folder.exists() {
            // Fails where it is of another user, who does so then.
            let _ = File::open(&folder).and_then(|folder| folder.set_modified(SystemTime::now()));
            return Ok(folder);
        }
        fs::create_dir_all(&self.templates)?;
        // Of several commands at once, one makes it.
        let turn = File::create(self.templates.join(format!("{id}.lock")))?;
        turn.lock()?;
        if folder.exists() {
            return Ok(folder);
        }
        progress(&format!("Preparing the {name} template. This takes a minute, the first time"));
        let new = Work::start(self.templates.join(format!("{id}.new")))?;
        let image = match &mut image {
            Some(image) => image,
            None => image.insert(Image::find(image_name, architecture)?),
        };
        self.make(&new.0, image, scripts, progress).with_context(|| format!("Couldn't prepare the {name} template"))?;
        let made = new.0.join("made");
        fs::create_dir(&made)?;
        for disk in [machine::SYSTEM, machine::DATA] {
            fs::rename(new.0.join(disk), made.join(disk))?;
        }
        fs::rename(made, &folder).context("Couldn't keep the template")?;
        self.delete_unused().context("Couldn't delete templates that nobody uses")?;
        Ok(folder)
    }

    fn delete_unused(&self) -> Result<()> {
        for entry in fs::read_dir(&self.templates)? {
            let entry = entry?;
            let data = entry.metadata()?;
            // The time of a file may be ahead.
            if data.is_dir() && data.modified()?.elapsed().is_ok_and(|unused| unused > TIME_TO_KEEP) {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    /// Writes a template's disks, for [`disk::receive`].
    pub fn send_template(&self, name: &str, to: &mut dyn Write) -> Result<()> {
        let folder = self.template(name, &mut |_| ())?;
        for disk in [machine::SYSTEM, machine::DATA] {
            disk::send(&folder.join(disk), to)?;
        }
        Ok(())
    }

    fn make(&self, folder: &Path, image: &mut Image, scripts: Vec<String>, progress: Progress) -> Result<()> {
        progress("Downloading the image");
        let mut file = File::create(folder.join(LAYERS))?;
        let layers = image.write_layers(&mut file)?;
        // A disk has whole blocks.
        file.set_len(layers.iter().sum::<u64>().next_multiple_of(4096))?;
        let variables = image.variables()?;
        for disk in [machine::SYSTEM, machine::DATA] {
            disk::create(&folder.join(disk))?;
        }
        let mut scripts: Vec<_> = scripts.into_iter().map(|script| ("Installing packages".to_owned(), script)).collect();
        scripts.push(("Finishing".to_owned(), [CHECK, "cd /", FINISH, &keep_variables(&variables)].concat()));

        let disks = [machine::SYSTEM, machine::DATA, LAYERS].map(str::to_owned);
        let size = Size { memory: Some(MEMORY.min(machine::computer()?.0 / 2)), processors: None, disk: None };
        self.start(folder, &Start::Install, &Agent::find(std::env::consts::ARCH)?, size, &disks)?;
        let request = Install { layers, scripts, variables, name_server: machine::GATEWAY.to_owned() };
        wait_for_connection(folder)?.ask(Request::Install(request), progress)?;
        let start = Instant::now();
        while machine::process(folder).is_some() {
            if start.elapsed() > TIME_TO_START {
                bail!("The machine doesn't shut down");
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}

fn wait_for_connection(folder: &Path) -> Result<Connection> {
    let start = Instant::now();
    loop {
        if let Ok(socket) = machine::open(folder)
            && let Some(connection) = connection(socket)
        {
            return Ok(connection);
        }
        if machine::process(folder).is_none() || start.elapsed() > TIME_TO_START {
            bail!("The machine for it didn't start. {}", machine::problem(folder));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// The folder of a template that is being made, and the machine that does it. Neither is left behind.
struct Work(PathBuf);

impl Work {
    fn start(folder: PathBuf) -> Result<Self> {
        // An earlier command may have been interrupted.
        drop(Self(folder.clone()));
        fs::create_dir(&folder)?;
        Ok(Self(folder))
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = end(&self.0);
        let _ = machine::delete(&self.0);
    }
}
