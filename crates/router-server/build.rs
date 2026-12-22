//! Embed the dashboard bundle (`web/dist`, built by Bun +
//! vite-plus in CI or locally) into the binary.
//!
//! `web/dist` is never committed: a fresh clone or a device
//! `cargo build` has no bundle, and the server must still
//! compile and serve a placeholder page. When the directory
//! exists at compile time every file in it (including the
//! precompressed `.br`/`.gz` siblings) is embedded via
//! `include_bytes!`; otherwise the file table is empty and
//! `web_ui` serves the placeholder.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn collect(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect(&path, base, out);
        } else if path.is_file()
            && let Ok(relative) = path.strip_prefix(base)
        {
            let name = relative.to_string_lossy().replace('\\', "/");
            out.push((name, path));
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let dist = manifest.join("../../web/dist");
    // Rebuild when the bundle appears, disappears or changes. The
    // parent dir is watched too: its mtime moves when `dist` is
    // created/removed even if the restored files keep old mtimes.
    println!(
        "cargo:rerun-if-changed={}",
        manifest.join("../../web").display()
    );
    println!("cargo:rerun-if-changed={}", dist.display());
    println!(
        "cargo:rerun-if-changed={}",
        dist.join("index.html").display()
    );

    let mut files = Vec::new();
    if dist.join("index.html").is_file() {
        collect(&dist, &dist, &mut files);
    }
    for (_, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let mut generated = String::from(
        "/// Dashboard files embedded at compile time: (path, bytes).\n\
         /// Empty when `web/dist` was absent at build time.\n\
         pub static FILES: &[(&str, &[u8])] = &[\n",
    );
    for (name, path) in &files {
        let _ = writeln!(
            generated,
            "    ({name:?}, include_bytes!({path:?})),",
            path = path.display().to_string()
        );
    }
    generated.push_str("];\n");

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("out dir"));
    std::fs::write(out_dir.join("web_assets.rs"), generated).expect("write web_assets.rs");
}
