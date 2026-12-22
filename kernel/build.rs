//! Puts a detector error model into the kernel image, for the shell's
//! `wstream`: krust has no files to read one from. Name the file, relative to
//! the repository's root, when you build:
//!
//! ```sh
//! KRUST_DEM=d5r50.dem make pi4
//! ```
//!
//! Without KRUST_DEM the kernel builds as usual, and `wstream` says that it has
//! no DEM.

use std::path::{Path, PathBuf};
use std::{env, fs};

fn main() {
    println!("cargo:rerun-if-env-changed=KRUST_DEM");
    println!("cargo:rerun-if-changed=build.rs");
    let (mut name, mut text) = (String::new(), String::new());
    if let Some(file) = env::var("KRUST_DEM").ok().filter(|f| !f.is_empty()) {
        // Build scripts run in the package's directory (kernel/).
        let path = Path::new("..").join(&file);
        println!("cargo:rerun-if-changed={}", path.display());
        text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("KRUST_DEM={file}: {e}"));
        name = path.file_name().unwrap().to_string_lossy().into_owned();
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("dem.txt");
    fs::write(out, text).unwrap();
    println!("cargo:rustc-env=KRUST_DEM_NAME={name}");
}
