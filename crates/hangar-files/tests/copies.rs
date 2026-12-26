//! Copies files from one folder to another, as the two sides do.

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use hangar_files::{Found, Target, name};
use tar::{Builder, EntryType, Header};
use tempfile::TempDir;

/// Two folders, `from` with some files and `to` with none.
struct Folders(TempDir);

impl Folders {
    fn new() -> Self {
        let folders = Self(tempfile::tempdir().unwrap());
        for folder in ["from/src/deep/er", "to"] {
            fs::create_dir_all(folders.path(folder)).unwrap();
        }
        folders.write("from/note", "note");
        folders.write("from/src/main", "main");
        folders.write("from/src/deep/er/file", "deep");
        fs::set_permissions(folders.path("from/src/main"), Permissions::from_mode(0o755)).unwrap();
        folders
    }

    fn path(&self, path: &str) -> PathBuf {
        // Not `join`, which has no slash at the end for nothing.
        PathBuf::from(format!("{}/{path}", self.0.path().display()))
    }

    fn write(&self, path: &str, text: &str) {
        fs::write(self.path(path), text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
    }

    /// The names of all that is in a folder.
    fn list(&self, path: &str) -> Vec<String> {
        let files = fs::read_dir(self.path(path)).unwrap();
        let mut names: Vec<_> = files.map(|file| file.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    fn mode(&self, path: &str) -> u32 {
        fs::symlink_metadata(self.path(path)).unwrap().permissions().mode() & 0o777
    }

    /// Copies, and returns what was told, or the error.
    fn copy(&self, from: &[&str], to: &str) -> Result<Vec<String>, String> {
        let from: Vec<_> = from.iter().map(|path| self.path(path)).collect();
        let names = from.iter().map(|path| name(path).map(Into::into)).collect();
        let (mut archive, mut told) = (vec![], vec![]);
        let found = Found::new(from, true).map_err(|error| error.to_string())?;
        let target = Target::new(self.path(to), names).map_err(|error| error.to_string())?;
        let is_complete = found.write(&mut archive, |text| told.push(text.to_owned())).unwrap();
        assert_eq!(is_complete, !told.iter().any(|text| text.starts_with("Couldn't read")), "{told:?}");
        target.read(&*archive).map_err(|error| format!("{error:#}"))?;
        Ok(told)
    }

    /// What becomes of an archive that Hangar wouldn't make, for one copy called `it`.
    fn receive(&self, to: &str, archive: &[u8]) -> Result<(), String> {
        let target = Target::new(self.path(to), vec![Some(OsString::from("it"))]).unwrap();
        target.read(archive).map_err(|error| format!("{error:#}"))
    }
}

#[test]
fn copies_are_named_as_by_cp() {
    let folders = Folders::new();
    // Into a folder, and with another name.
    assert_eq!(folders.copy(&["from/note"], "to"), Ok(vec![]));
    folders.copy(&["from/note"], "to/other").unwrap();
    assert_eq!((folders.read("to/note"), folders.read("to/other")), ("note".into(), "note".into()));
    folders.copy(&["from/src"], "to").unwrap();
    folders.copy(&["from/src/"], "to/new").unwrap();
    folders.copy(&["from/src"], "to/slash/").unwrap();
    for copy in ["src", "new", "slash"] {
        assert_eq!(folders.read(&format!("to/{copy}/deep/er/file")), "deep");
    }
    // All that is in a folder.
    fs::create_dir(folders.path("to/all")).unwrap();
    folders.copy(&["from/."], "to/all").unwrap();
    assert_eq!(folders.list("to/all"), ["note", "src"]);
    // Several.
    fs::create_dir(folders.path("to/several")).unwrap();
    folders.copy(&["from/note", "from/src/deep"], "to/several").unwrap();
    assert_eq!(folders.list("to/several"), ["deep", "note"]);

    let error = |from: &[&str], to| folders.copy(from, to).unwrap_err().replace(folders.0.path().to_str().unwrap(), "");
    assert_eq!(error(&["from/none"], "to"), "There is no /from/none");
    assert_eq!(error(&["from/note"], "to/none/file"), "There is no folder /to/none");
    assert_eq!(error(&["from/note", "from/src"], "to/none"), "There is no folder /to/none");
    assert_eq!(error(&["from/note"], "to/none/"), "Couldn't write /to/none/: There is no such folder");
    assert!(!folders.path("to/none").exists());
}

#[test]
fn a_folder_is_copied_only_if_that_is_wanted() {
    let folders = Folders::new();
    let error = Found::new(vec![folders.path("from/src")], false).err().unwrap();
    assert!(error.to_string().ends_with("from/src is a folder. Add -r to copy it with all that is in it"), "{error}");
    Found::new(vec![folders.path("from/note")], false).unwrap();
}

#[test]
fn what_is_there_is_replaced_or_kept() {
    let folders = Folders::new();
    folders.copy(&["from/src"], "to").unwrap();
    folders.write("to/src/own", "own");
    folders.write("to/src/deep/er/file", "changed, and longer");
    folders.copy(&["from/src"], "to").unwrap();
    assert_eq!((folders.read("to/src/own"), folders.read("to/src/deep/er/file")), ("own".into(), "deep".into()));
    assert_eq!(folders.list("to/src"), ["deep", "main", "own"]);

    // A file is never put in the place of a folder, nor the other way around.
    folders.write("from/deep", "a file");
    let error = folders.copy(&["from/deep"], "to/src").unwrap_err();
    assert!(error.ends_with("to/src/deep: It is a folder"), "{error}");
    fs::create_dir(folders.path("from/own")).unwrap();
    let error = folders.copy(&["from/own"], "to/src").unwrap_err();
    assert!(error.ends_with("to/src/own is not a folder"), "{error}");
    let socket = UnixListener::bind(folders.path("to/socket")).unwrap();
    let error = folders.copy(&["from/note"], "to/socket").unwrap_err();
    assert!(error.ends_with("to/socket: It is neither a file nor a folder"), "{error}");
    drop(socket);
}

#[test]
fn a_folder_can_be_copied_into_itself() {
    let folders = Folders::new();
    folders.copy(&["from/src"], "from/src/copy").unwrap();
    assert_eq!(folders.list("from/src"), ["copy", "deep", "main"]);
    assert_eq!(folders.list("from/src/copy"), ["deep", "main"]);
    folders.copy(&["from/note"], "from/note").unwrap();
    assert_eq!(folders.read("from/note"), "note");
}

#[test]
fn files_keep_what_matters() {
    let folders = Folders::new();
    let long = "long".repeat(60);
    let targets = ["../note", "./deep//er/", "/no/such/file", &format!("{long}/{long}")];
    for (number, target) in targets.iter().enumerate() {
        symlink(target, folders.path(&format!("from/src/link{number}"))).unwrap();
    }
    folders.write(&format!("from/src/{long}"), "long");
    fs::create_dir(folders.path(&format!("from/src/{long}s"))).unwrap();
    folders.write(&format!("from/src/{long}s/{long}"), "longer");
    let bytes: Vec<u8> = (0..3_000_000u32).map(|number| (number % 251) as u8).collect();
    fs::write(folders.path("from/src/big"), &bytes).unwrap();
    // As the folders of Go's modules.
    fs::set_permissions(folders.path("from/src/deep"), Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(folders.path("from/src/deep/er/file"), Permissions::from_mode(0o444)).unwrap();
    folders.copy(&["from/src"], "to").unwrap();

    for (number, target) in targets.iter().enumerate() {
        assert_eq!(fs::read_link(folders.path(&format!("to/src/link{number}"))).unwrap().to_str().unwrap(), *target);
    }
    assert_eq!(
        (folders.read(&format!("to/src/{long}")), folders.read(&format!("to/src/{long}s/{long}"))),
        ("long".into(), "longer".into())
    );
    assert!(fs::read(folders.path("to/src/big")).unwrap() == bytes);
    let modes = ["main", "big", "deep", "deep/er", "deep/er/file"].map(|path| folders.mode(&format!("to/src/{path}")));
    assert_eq!(modes, [0o755, 0o644, 0o555, 0o755, 0o444]);
    for side in ["from", "to"] {
        fs::set_permissions(folders.path(&format!("{side}/src/deep")), Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn a_link_that_is_named_stands_for_its_target() {
    let folders = Folders::new();
    symlink("note", folders.path("from/link")).unwrap();
    symlink("src", folders.path("from/folder")).unwrap();
    folders.copy(&["from/link", "from/folder"], "to").unwrap();
    assert!(!folders.path("to/link").is_symlink() && !folders.path("to/folder").is_symlink());
    assert_eq!((folders.read("to/link"), folders.read("to/folder/main")), ("note".into(), "main".into()));

    // So does one where the copy goes.
    folders.write("to/real", "old");
    symlink("real", folders.path("to/named")).unwrap();
    folders.copy(&["from/note"], "to/named").unwrap();
    assert!(folders.path("to/named").is_symlink());
    assert_eq!(folders.read("to/real"), "note");
}

#[test]
fn what_cannot_be_copied_is_told() {
    let folders = Folders::new();
    let _socket = UnixListener::bind(folders.path("from/src/socket")).unwrap();
    let told = folders.copy(&["from/src"], "to").unwrap();
    assert!(told.len() == 1 && told[0].ends_with("src/socket is left out, as it is neither a file, a folder nor a link"), "{told:?}");
    // This does nothing for `root`.
    for path in ["from/src/main", "from/src/deep/er"] {
        fs::set_permissions(folders.path(path), Permissions::from_mode(0o000)).unwrap();
    }
    let may_read_all = fs::read(folders.path("from/src/main")).is_ok();
    let told = folders.copy(&["from/src"], "to/some").unwrap();
    fs::set_permissions(folders.path("from/src/deep/er"), Permissions::from_mode(0o755)).unwrap();
    if !may_read_all {
        assert_eq!(
            told.iter().filter(|text| text.starts_with("Couldn't read") && text.contains("Permission denied")).count(),
            2,
            "{told:?}"
        );
        assert_eq!(folders.list("to/some"), ["deep"]);
    }
}

/// An archive as someone hostile might make it: of files with a kind, a path, and a link's target or a file's text.
fn archive(files: &[(EntryType, &str, &str)]) -> Vec<u8> {
    let mut archive = Builder::new(vec![]);
    for (kind, path, content) in files {
        let mut header = Header::new_gnu();
        header.set_entry_type(*kind);
        header.set_mode(0o4777);
        // As it is, with what the crate wouldn't write.
        header.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
        let is_file = *kind == EntryType::Regular;
        if !is_file {
            header.set_link_name_literal(content).unwrap();
        }
        header.set_size(if is_file { content.len() as u64 } else { 0 });
        header.set_cksum();
        archive.append(&header, if is_file { content.as_bytes() } else { &[] }).unwrap();
    }
    archive.into_inner().unwrap()
}

#[test]
fn nothing_gets_out_of_the_target() {
    use EntryType::{Directory, Link, Regular, Symlink};
    let folders = Folders::new();
    fs::create_dir(folders.path("outside")).unwrap();
    folders.write("outside/file", "safe");
    let outside = folders.path("outside");
    let outside = outside.to_str().unwrap();
    let file = format!("{outside}/file");
    let attempts: &[&[(EntryType, &str, &str)]] = &[
        &[(Regular, "0/../../outside/file", "bad")],
        &[(Regular, "../outside/file", "bad")],
        &[(Regular, &file, "bad")],
        &[(Regular, "1", "bad")],
        &[(Regular, "it", "bad")],
        &[(Directory, "0", ""), (Symlink, "0/link", outside), (Regular, "0/link/file", "bad")],
        &[(Directory, "0", ""), (Symlink, "0/link", outside), (Directory, "0/link", ""), (Regular, "0/link/file", "bad")],
        &[(Directory, "0", ""), (Symlink, "0/link", outside), (Directory, "0/link/new", "")],
        &[(Symlink, "0", outside), (Regular, "0/file", "bad")],
        &[(Symlink, "0", outside), (Directory, "0", ""), (Regular, "0/file", "bad")],
        &[(Directory, "0", ""), (Link, "0/link", &file), (Regular, "0/link", "bad")],
        &[(EntryType::Fifo, "0", "")],
    ];
    for (number, files) in attempts.iter().enumerate() {
        // As a copy with a new name, and in a folder that is there.
        for is_there in [false, true] {
            let to = format!("to/{number}-{is_there}");
            if is_there {
                fs::create_dir(folders.path(&to)).unwrap();
            }
            folders.receive(&to, &archive(files)).expect_err(&format!("{files:?}"));
        }
    }
    // A file replaces a link that came before it.
    folders.receive("to/file", &archive(&[(Symlink, "0", &file), (Regular, "0", "new")])).unwrap();
    assert_eq!(folders.read("to/file"), "new");
    assert_eq!(folders.mode("to/file") & !0o022, 0o755);
    assert_eq!((folders.list("outside"), folders.read("outside/file")), (vec!["file".to_owned()], "safe".to_owned()));
}

#[test]
fn a_file_is_there_as_a_whole_or_not_at_all() {
    let folders = Folders::new();
    folders.write("to/file", "old");
    let mut sent = vec![];
    folders.write("from/big", &"new ".repeat(10_000));
    Found::new(vec![folders.path("from/big")], false).unwrap().write(&mut sent, |_| ()).unwrap();
    let error = folders.receive("to/file", &sent[..20_000]).unwrap_err();
    assert!(error.ends_with("to/file: Not all of it arrived"), "{error}");
    assert_eq!((folders.read("to/file"), folders.list("to")), ("old".into(), vec!["file".to_owned()]));

    // One that can't be sent on ends the archive's writing.
    struct Full;
    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("full"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    Found::new(vec![folders.path("from/big")], false).unwrap().write(Full, |_| ()).unwrap_err();
}

#[test]
fn names_are_those_of_the_last_part() {
    let names =
        ["a/b", "a/b/", "/a", "a", ".", "a/.", "a/..", "..", "/", ""].map(|path| name(Path::new(path)).map(|name| name.to_str().unwrap()));
    assert_eq!(names, [Some("b"), Some("b"), Some("a"), Some("a"), None, None, None, None, None, None]);
}
