//! `cargo xtask dist`: the release archives. The binaries are built in a Debian bookworm
//! container, so they run on bookworm and newer; the book is built with `mdbook` on the
//! host. Everything lands in `target/dist`, with `SHA256SUMS`.

use anyhow::Context;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The image the release binaries are built in.
const BUILD_IMAGE: &str = "docker.io/library/rust:1.100-slim-bookworm";

/// The packages that have a binary in a release.
const PACKAGES: &[&str] = &[
    "letopis",
    "letopis-finance",
    "letopis-desk",
    "letopis-collect",
];

/// Where one file of an archive comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// A binary built by this task.
    Built(&'static str),
    /// A file of the repository.
    Repo(&'static str),
    /// The built documentation book, a whole folder.
    Book,
}

/// One archive: the part of its name after the version, and its files with their paths
/// below the archive's single top folder.
struct Archive {
    suffix: &'static str,
    files: &'static [(Source, &'static str)],
}

/// Every archive of a release.
const ARCHIVES: &[Archive] = &[
    Archive {
        suffix: "x86_64-linux-server",
        files: &[
            (Source::Built("letopis"), "letopis"),
            (
                Source::Built("letopis-finance"),
                "plugins/finance/letopis-finance",
            ),
            (
                Source::Repo("crates/letopis-finance/plugin.toml"),
                "plugins/finance/plugin.toml",
            ),
            (Source::Repo("letopis.example.toml"), "letopis.example.toml"),
            (Source::Repo("deploy/compose.yml"), "deploy/compose.yml"),
            (
                Source::Repo("deploy/letopis.toml.example"),
                "deploy/letopis.toml.example",
            ),
            (Source::Repo("deploy/release-README.md"), "README.md"),
            (Source::Repo("LICENSE"), "LICENSE"),
        ],
    },
    Archive {
        suffix: "x86_64-linux-desktop",
        files: &[
            (Source::Built("letopis-desk"), "letopis-desk"),
            (Source::Built("letopis-collect"), "letopis-collect"),
            (
                Source::Repo("integrations/desk/README.md"),
                "desk/README.md",
            ),
            (
                Source::Repo("integrations/desk/desk.example.toml"),
                "desk/desk.example.toml",
            ),
            (
                Source::Repo("integrations/collector/README.md"),
                "collector/README.md",
            ),
            (
                Source::Repo("integrations/collector/collect.example.toml"),
                "collector/collect.example.toml",
            ),
            (
                Source::Repo("integrations/collector/letopis-collect.service"),
                "collector/letopis-collect.service",
            ),
            (
                Source::Repo("integrations/collector/letopis-collect.timer"),
                "collector/letopis-collect.timer",
            ),
            (Source::Repo("LICENSE"), "LICENSE"),
        ],
    },
    Archive {
        suffix: "docs",
        files: &[(Source::Book, "book")],
    },
];

/// The archive's top folder name; the file is this plus `.tar.gz`.
fn folder(version: &str, archive: &Archive) -> String {
    format!("letopis-{version}-{}", archive.suffix)
}

/// The argv that builds the release binaries in the container: the sources read-only,
/// the build and registry caches kept under `target/dist-cache`.
fn build_argv(engine: &str, root: &Path, cache: &Path) -> Vec<String> {
    let mount = |from: &Path, to: &str| format!("{}:{to}", from.display());
    let mut argv = vec![
        engine.to_string(),
        "run".into(),
        "--rm".into(),
        "-v".into(),
        mount(root, "/src:ro"),
        "-v".into(),
        mount(&cache.join("target"), "/target"),
        "-v".into(),
        mount(&cache.join("registry"), "/usr/local/cargo/registry"),
        "-e".into(),
        "CARGO_TARGET_DIR=/target".into(),
        "-w".into(),
        "/src".into(),
        BUILD_IMAGE.into(),
        "cargo".into(),
        "build".into(),
        "--release".into(),
        "--locked".into(),
    ];
    for package in PACKAGES {
        argv.push("-p".into());
        argv.push((*package).into());
    }
    argv
}

/// Build the binaries and the book, pack the archives and write their checksums.
#[allow(
    clippy::print_stdout,
    reason = "xtask prints its progress; that is the job of the dist task"
)]
pub fn run() -> anyhow::Result<()> {
    let root = std::env::current_dir().context("finding the workspace folder")?;
    anyhow::ensure!(
        root.join("Cargo.lock").is_file(),
        "run `cargo xtask dist` from the workspace folder"
    );
    let engine = ["podman", "docker"]
        .into_iter()
        .find(|program| on_path(program))
        .context("podman or docker is needed to build the release binaries")?;
    let cache = root.join("target/dist-cache");
    for dir in ["target", "registry"] {
        std::fs::create_dir_all(cache.join(dir)).context("creating the build cache")?;
    }
    let out = root.join("target/dist");
    remove_dir(&out)?;
    let staging = out.join("staging");
    std::fs::create_dir_all(&staging).context("creating target/dist")?;

    println!("== binaries ({engine}, {BUILD_IMAGE})");
    execute(&build_argv(engine, &root, &cache), &root)?;
    println!("== book");
    execute(&["mdbook".to_string(), "build".to_string()], &root)?;

    let version = env!("CARGO_PKG_VERSION");
    let mut names = Vec::new();
    for archive in ARCHIVES {
        let top = folder(version, archive);
        for (source, destination) in archive.files {
            let from = source_path(&root, &cache, *source);
            copy(&from, &staging.join(&top).join(destination))?;
        }
        let file = format!("{top}.tar.gz");
        println!("== {file}");
        let tar = [
            "tar".to_string(),
            "-czf".into(),
            format!("../{file}"),
            top.clone(),
        ];
        execute(&tar, &staging)?;
        names.push(file);
    }
    remove_dir(&staging)?;

    checksums(&out, &names)?;
    println!("release files are in {}", out.display());
    Ok(())
}

/// Write `SHA256SUMS` for the named files of `out`, in `sha256sum -c` form.
#[allow(
    clippy::disallowed_methods,
    reason = "xtask may spawn processes (ARCHITECTURE.md R3): argv only, never a shell"
)]
fn checksums(out: &Path, names: &[String]) -> anyhow::Result<()> {
    let sums = Command::new("sha256sum")
        .args(names)
        .current_dir(out)
        .output()
        .context("running sha256sum")?;
    anyhow::ensure!(sums.status.success(), "sha256sum failed");
    std::fs::write(out.join("SHA256SUMS"), sums.stdout).context("writing SHA256SUMS")
}

/// The file or folder a source stands for.
fn source_path(root: &Path, cache: &Path, source: Source) -> PathBuf {
    match source {
        Source::Built(binary) => cache.join("target/release").join(binary),
        Source::Repo(path) => root.join(path),
        Source::Book => root.join("target/book"),
    }
}

/// Copy a file, or a folder with everything in it, creating the parents.
fn copy(from: &Path, to: &Path) -> anyhow::Result<()> {
    if from.is_dir() {
        for entry in
            std::fs::read_dir(from).with_context(|| format!("listing {}", from.display()))?
        {
            let entry = entry.context("reading a directory entry")?;
            copy(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).context("creating an archive folder")?;
    }
    std::fs::copy(from, to).with_context(|| format!("copying {}", from.display()))?;
    Ok(())
}

/// Remove a folder if it is there.
fn remove_dir(dir: &Path) -> anyhow::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("removing {}", dir.display())),
    }
}

/// Whether an executable of this name sits in a `PATH` directory.
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

#[allow(
    clippy::disallowed_methods,
    reason = "xtask may spawn processes (ARCHITECTURE.md R3): argv only, never a shell"
)]
fn execute(argv: &[String], dir: &Path) -> anyhow::Result<()> {
    let (program, args) = argv.split_first().context("empty command")?;
    let status = Command::new(program)
        .args(args)
        .current_dir(dir)
        .status()
        .with_context(|| format!("running {program}"))?;
    anyhow::ensure!(status.success(), "{program} failed: {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
    }

    #[test]
    fn the_archives_carry_the_version_and_one_top_folder_each() {
        let names: Vec<String> = ARCHIVES.iter().map(|a| folder("9.8.7", a)).collect();
        assert_eq!(
            names,
            [
                "letopis-9.8.7-x86_64-linux-server",
                "letopis-9.8.7-x86_64-linux-desktop",
                "letopis-9.8.7-docs",
            ]
        );
    }

    #[test]
    fn every_listed_repository_file_exists_and_every_built_binary_is_built() {
        for archive in ARCHIVES {
            for (source, destination) in archive.files {
                assert!(!destination.starts_with('/'), "{destination}");
                match source {
                    Source::Repo(path) => assert!(workspace().join(path).is_file(), "{path}"),
                    Source::Built(binary) => assert!(PACKAGES.contains(binary), "{binary}"),
                    Source::Book => {}
                }
            }
        }
    }

    #[test]
    fn the_checksum_lines_name_each_file() {
        let dir = std::env::temp_dir().join(format!("letopis-sums-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("a.tar.gz"), "abc").expect("write");
        checksums(&dir, &["a.tar.gz".to_string()]).expect("sums");
        let text = std::fs::read_to_string(dir.join("SHA256SUMS")).expect("read");
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(
            text,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  a.tar.gz\n"
        );
    }

    #[test]
    fn the_build_is_locked_and_the_sources_are_read_only() {
        let argv = build_argv("podman", Path::new("/w"), Path::new("/w/c"));
        assert!(argv.contains(&"/w:/src:ro".to_string()), "{argv:?}");
        assert!(argv.contains(&"--locked".to_string()), "{argv:?}");
        assert!(!argv.contains(&"-c".to_string()), "no shell: {argv:?}");
    }
}
