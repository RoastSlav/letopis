//! The documentation check: the book's table of contents and the relative links of the
//! Markdown it is built from. Run as part of `arch-check`, so CI runs it.

use anyhow::Context;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Every problem in the documentation under `root`: a `docs/SUMMARY.md` entry without a
/// file, a page under `docs/` that the summary does not list, and a relative link or
/// `{{#include}}` that points at nothing. No `docs/SUMMARY.md` is itself a problem.
pub fn violations(root: &Path) -> anyhow::Result<Vec<String>> {
    let docs = root.join("docs");
    let summary_path = docs.join("SUMMARY.md");
    if !summary_path.is_file() {
        return Ok(vec!["docs/SUMMARY.md is missing".to_string()]);
    }
    let mut pages = Vec::new();
    markdown_files(&docs, &mut pages)?;
    let listed: BTreeSet<PathBuf> = targets(&read(&summary_path)?)
        .into_iter()
        .filter_map(|target| local(&docs, &target))
        .collect();

    let mut found = Vec::new();
    for page in &pages {
        if *page != summary_path && !listed.contains(page) {
            found.push(format!(
                "{}: not listed in docs/SUMMARY.md",
                name(root, page)
            ));
        }
    }
    let root_files = ["README.md", "CHANGELOG.md", "CONTRIBUTING.md"];
    let extra = root_files.iter().map(|file| root.join(file));
    for page in pages.into_iter().chain(extra.filter(|path| path.is_file())) {
        let text = read(&page)?;
        let dir = page.parent().unwrap_or(root);
        for target in targets(&text) {
            if let Some(path) = local(dir, &target)
                && !path.exists()
            {
                found.push(format!("{}: broken link {target}", name(root, &page)));
            }
        }
    }
    Ok(found)
}

/// The text of one file.
fn read(path: &Path) -> anyhow::Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

/// The path shown in a message: relative to the workspace root.
fn name(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Collects every `.md` file under `dir`.
fn markdown_files(dir: &Path, into: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))? {
        let path = entry.context("reading a directory entry")?.path();
        if path.is_dir() {
            markdown_files(&path, into)?;
        } else if path.extension().is_some_and(|ext| ext == "md") {
            into.push(path);
        }
    }
    into.sort();
    Ok(())
}

/// The link and include targets written outside code fences and code spans.
fn targets(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        // An include is expanded inside fences too.
        if let Some((_, rest)) = line.split_once("{{#include ")
            && let Some((inside, _)) = rest.split_once("}}")
        {
            let file = inside.split(':').next().unwrap_or(inside);
            found.push(file.trim().to_string());
        }
        if fenced {
            continue;
        }
        // Every second piece between backticks is a code span.
        for prose in line.split('`').step_by(2) {
            for after in prose.split("](").skip(1) {
                if let Some((target, _)) = after.split_once(')') {
                    found.push(target.trim().to_string());
                }
            }
        }
    }
    found
}

/// The file a target names, seen from `dir`; `None` for web addresses and anchors.
fn local(dir: &Path, target: &str) -> Option<PathBuf> {
    let file = target.split('#').next().unwrap_or(target);
    if file.is_empty() || file.contains("://") || file.starts_with("mailto:") {
        return None;
    }
    let mut path = PathBuf::new();
    // Spaces are the one escape Markdown links need here.
    for part in dir.join(file.replace("%20", " ")).components() {
        match part {
            std::path::Component::ParentDir => {
                path.pop();
            }
            std::path::Component::CurDir => {}
            other => path.push(other),
        }
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway documentation tree, removed when dropped.
    struct Tree(PathBuf);

    impl Tree {
        fn new(test: &str, files: &[(&str, &str)]) -> Self {
            let root =
                std::env::temp_dir().join(format!("letopis-docs-{test}-{}", std::process::id()));
            for (file, text) in files {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
                std::fs::write(path, text).expect("write");
            }
            Self(root)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_complete_tree_has_no_violations() {
        let tree = Tree::new(
            "ok",
            &[
                ("docs/SUMMARY.md", "- [A](a.md)\n- [B](sub/b.md)\n"),
                ("With Space/c.md", "c\n"),
                (
                    "docs/a.md",
                    "[b](sub/b.md#x) [web](https://example.com) `[no](gone.md)` [c](../With%20Space/c.md)\n",
                ),
                (
                    "docs/sub/b.md",
                    "{{#include ../../NOTE.md:2:}}\n```\n[no](gone.md)\n```\n",
                ),
                ("NOTE.md", "note\n"),
            ],
        );
        assert_eq!(violations(&tree.0).expect("check"), Vec::<String>::new());
    }

    #[test]
    fn an_unlisted_page_a_missing_entry_and_a_broken_include_are_reported() {
        let tree = Tree::new(
            "bad",
            &[
                ("docs/SUMMARY.md", "- [A](a.md)\n- [Gone](gone.md)\n"),
                ("docs/a.md", "{{#include nothing.md}}\n"),
                ("docs/stray.md", "stray\n"),
            ],
        );
        let found = violations(&tree.0).expect("check").join("\n");
        assert!(found.contains("docs/stray.md: not listed"), "{found}");
        assert!(found.contains("broken link gone.md"), "{found}");
        assert!(found.contains("broken link nothing.md"), "{found}");
    }
}
