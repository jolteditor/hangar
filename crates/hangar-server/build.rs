//! Has the files of the web interface be part of the server, if they were built before: with `npm run build` in `web`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs};

fn main() {
    let folder = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../web/dist");
    // It is there in any case, so that this runs again only once something is in it.
    println!("cargo::rerun-if-changed={}", folder.display());
    let folder = folder.join("files");
    let mut files = vec![];
    find(&folder, &mut files);
    files.sort();
    let mut list = "static FILES: &[(&str, &[u8])] = &[\n".to_owned();
    for file in files {
        let name = file.strip_prefix(&folder).unwrap().to_str().unwrap();
        writeln!(list, "    ({name:?}, include_bytes!({:?})),", fs::canonicalize(&file).unwrap()).unwrap();
    }
    list.push_str("];\n");
    fs::write(Path::new(&env::var("OUT_DIR").unwrap()).join("files.rs"), list).unwrap();
}

fn find(folder: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).into_iter().flatten() {
        let path = entry.unwrap().path();
        if path.is_dir() { find(&path, files) } else { files.push(path) }
    }
}
