//! The templates that bays which Hangar runs itself are made from. Each is a folder, whose name says what it was made from.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use hangar_proto::Install;

use crate::registry::{Image, Login};
use crate::template::{CHECK, FINISH, built_in, keep_variables, read};
use crate::{Progress, process, short_hash};

/// The file with an image's layers.
pub const LAYERS: &str = "layers";

/// Part of the templates' names. To be raised when they are made in another way.
const REVISION: u32 = 1;

/// After this long, a template that nobody has used is deleted when there is another, and so is a program that machines ran on.
pub const TIME_TO_KEEP: Duration = Duration::from_secs(30 * 24 * 3600);

#[derive(Clone)]
pub struct Templates {
    pub folder: PathBuf,
}

/// Makes a template's parts in a new folder, of an image and the scripts to run in it.
type Make<'a> = &'a dyn Fn(&Path, &mut Image, Vec<String>, Progress) -> Result<()>;

impl Templates {
    /// The folder with the template's parts, which are made if there are none. If the template was prepared by [`Templates::prepare`], it is
    /// that one, for which nobody asks the registry.
    pub fn get(&self, name: &str, parts: [&str; 2], make: Make, progress: Progress) -> Result<PathBuf> {
        if let Ok(id) = fs::read_to_string(self.kept(name)) {
            let folder = self.folder.join(id);
            if folder.exists() {
                return Ok(folder);
            }
        }
        self.find(name, None, parts, make, progress)
    }

    /// Gets a template ready as it is in the registry now, for bays whose process can't do so itself.
    pub fn prepare(&self, name: &str, login: Option<Login>, parts: [&str; 2], make: Make, progress: Progress) -> Result<()> {
        let folder = self.find(name, login, parts, make, progress)?;
        // The names of Hangar's own say which they are.
        if built_in(name).is_none() {
            let new = self.folder.join(format!("{}.{}.new-name", short_hash(name), std::process::id()));
            fs::write(&new, folder.file_name().context("The template has no name")?.as_encoded_bytes())?;
            fs::rename(new, self.kept(name))?;
        }
        Ok(())
    }

    /// The file that says which template an image's name led to.
    fn kept(&self, name: &str) -> PathBuf {
        self.folder.join(format!("{}.name", short_hash(name)))
    }

    fn find(&self, name: &str, login: Option<Login>, parts: [&str; 2], make: Make, progress: Progress) -> Result<PathBuf> {
        let architecture = std::env::consts::ARCH;
        let (image_name, scripts, mut image, id) = match built_in(name) {
            Some(dockerfile) => {
                let (image, scripts) = read(dockerfile);
                (image, scripts, None, format!("{name}-{}", short_hash(format!("{REVISION} {architecture} {dockerfile}"))))
            }
            None => {
                let image = Image::find(name, architecture, login)?;
                let id = format!("image-{}", short_hash(format!("{REVISION} {}", image.digest)));
                (name, vec![], Some(image), id)
            }
        };
        let folder = self.folder.join(&id);
        if folder.exists() {
            // Fails where it is of another user, who does so then.
            let _ = File::open(&folder).and_then(|folder| folder.set_modified(SystemTime::now()));
            return Ok(folder);
        }
        fs::create_dir_all(&self.folder)?;
        // Of several commands at once, one makes it.
        let turn = File::create(self.folder.join(format!("{id}.lock")))?;
        turn.lock()?;
        if folder.exists() {
            return Ok(folder);
        }
        progress(&format!("Preparing the {name} template. This takes a minute, the first time"));
        let new = Work::start(self.folder.join(format!("{id}.new")))?;
        let image = match &mut image {
            Some(image) => image,
            None => image.insert(Image::find(image_name, architecture, None)?),
        };
        make(&new.0, image, scripts, progress).with_context(|| format!("Couldn't prepare the {name} template"))?;
        let made = new.0.join("made");
        fs::create_dir(&made)?;
        for part in parts {
            fs::rename(new.0.join(part), made.join(part))?;
        }
        fs::rename(made, &folder).context("Couldn't keep the template")?;
        self.delete_unused().context("Couldn't delete templates that nobody uses")?;
        Ok(folder)
    }

    fn delete_unused(&self) -> Result<()> {
        for entry in fs::read_dir(&self.folder)? {
            let entry = entry?;
            let data = entry.metadata()?;
            // The time of a file may be ahead.
            if data.is_dir() && data.modified()?.elapsed().is_ok_and(|unused| unused > TIME_TO_KEEP) {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }
}

/// Downloads the image to [`LAYERS`] in this folder. The answer is what the agent has to do with it.
pub fn download(folder: &Path, image: &mut Image, scripts: Vec<String>, name_server: String, progress: Progress) -> Result<Install> {
    progress("Downloading the image");
    let mut file = File::create(folder.join(LAYERS))?;
    let layers = image.write_layers(&mut file)?;
    // It may be a disk, which has whole blocks.
    file.set_len(layers.iter().sum::<u64>().next_multiple_of(4096))?;
    let variables = image.variables()?;
    let mut scripts: Vec<_> = scripts.into_iter().map(|script| ("Installing packages".to_owned(), script)).collect();
    scripts.push(("Finishing".to_owned(), [CHECK, "cd /", FINISH, &keep_variables(&variables)].concat()));
    Ok(Install { layers, scripts, variables, name_server })
}

/// The folder of a template that is being made, and the process that does it. Neither is left behind.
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
        let _ = process::end(&self.0);
        let _ = process::delete(&self.0);
    }
}
