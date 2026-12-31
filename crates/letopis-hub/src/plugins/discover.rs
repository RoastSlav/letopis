//! Finding plugins: `<dir>/<name>/plugin.toml`, its manifest and its program.

use std::path::{Component, Path, PathBuf};

use letopis_plugin_sdk::Manifest;

/// The manifest file inside a plugin directory.
const MANIFEST_FILE: &str = "plugin.toml";

/// A plugin found on disk with a valid manifest and a program inside its own directory.
#[derive(Debug, Clone)]
pub struct Found {
    /// The plugin's name (its directory name, equal to the manifest name).
    pub name: String,
    /// `<dir>/<name>`.
    pub dir: PathBuf,
    /// The parsed manifest.
    pub manifest: Manifest,
    /// The canonical path of `command[0]`, inside `dir`.
    pub program: PathBuf,
    /// The exact bytes of `plugin.toml` that were parsed (they are part of the approval).
    pub manifest_bytes: Vec<u8>,
}

/// A directory that is not a usable plugin, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// The directory's name.
    pub name: String,
    /// What is wrong, in one line.
    pub reason: String,
}

/// Finds the plugin `name` under `root`.
///
/// # Errors
///
/// A one-line reason: no directory or manifest, a manifest that does not parse, a manifest
/// name that differs from the directory, or a `command[0]` that is absolute, climbs out with
/// `..`, does not exist, or leaves the plugin directory (a symlink out).
pub fn find_plugin(root: &Path, name: &str) -> Result<Found, String> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        return Err("not a plugin directory name".into());
    }
    let dir = root.join(name);
    let manifest_bytes = std::fs::read(dir.join(MANIFEST_FILE))
        .map_err(|e| format!("cannot read {MANIFEST_FILE}: {}", e.kind()))?;
    let text = std::str::from_utf8(&manifest_bytes)
        .map_err(|_| format!("{MANIFEST_FILE} is not UTF-8"))?;
    let manifest = Manifest::parse(text).map_err(|e| e.to_string())?;
    if manifest.name != name {
        return Err(format!(
            "directory `{name}` does not match the manifest name `{}`",
            manifest.name
        ));
    }
    let program = resolve_program(&dir, &manifest.command[0])?;
    Ok(Found {
        name: name.to_string(),
        dir,
        manifest,
        program,
        manifest_bytes,
    })
}

/// `command[0]` as a file inside `dir`: relative, plain components only, a real file after
/// symlinks are followed, and still under `dir`.
fn resolve_program(dir: &Path, command: &str) -> Result<PathBuf, String> {
    let relative = Path::new(command);
    if !relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(format!(
            "command[0] `{command}` must be a plain path inside the plugin directory"
        ));
    }
    let program = dir
        .join(relative)
        .canonicalize()
        .map_err(|e| format!("program `{command}` not found: {}", e.kind()))?;
    let root = dir
        .canonicalize()
        .map_err(|e| format!("cannot resolve the plugin directory: {}", e.kind()))?;
    if !program.starts_with(&root) {
        return Err(format!(
            "program `{command}` is outside the plugin directory"
        ));
    }
    if !program.is_file() {
        return Err(format!("program `{command}` is not a file"));
    }
    Ok(program)
}

/// Every directory under `root`, as a plugin or the reason it is skipped, sorted by name.
/// Files and unreadable roots give nothing.
pub fn discover_all(root: &Path) -> Vec<Result<Found, Skipped>> {
    let Ok(read) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| find_plugin(root, &name).map_err(|reason| Skipped { name, reason }))
        .collect()
}
