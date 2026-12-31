//! The crate dependency rules (ARCHITECTURE.md §2, R1–R6) as data, plus the checks that
//! apply them to workspace metadata. The R7 file-size rule lives in [`lines`]. The rules
//! are copied from the crate table there; when the table changes, change this table too.

use anyhow::Context;
use cargo_metadata::{DependencyKind, Metadata};
use std::collections::HashSet;

/// Which section of a manifest a dependency is declared in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepKind {
    /// `[dependencies]` or `[build-dependencies]`: linked into the crate itself.
    Normal,
    /// `[dev-dependencies]`: linked into tests, benches and examples only.
    Dev,
}

/// One workspace crate, as seen by [`check`].
pub struct CrateInfo {
    /// Crate name as given in its `Cargo.toml`.
    pub name: String,
    /// Every dependency the manifest declares, with the section it is declared in.
    pub deps: Vec<(String, DepKind)>,
    /// Whether the manifest contains `[lints] workspace = true` (R6).
    pub lints_workspace: bool,
}

/// Internal crates and the internal crates each may depend on (ARCHITECTURE.md §2 table).
const ALLOWED: &[(&str, &[&str])] = &[
    ("letopis-core", &[]),
    ("letopis-config", &[]),
    ("letopis-store", &["letopis-core"]),
    ("letopis-llm", &["letopis-core"]),
    ("letopis-fetch", &["letopis-core"]),
    ("letopis-engine", &["letopis-core"]),
    ("letopis-chat", &["letopis-core"]),
    ("letopis-vault", &["letopis-core"]),
    ("letopis-api", &["letopis-core", "letopis-engine"]),
    ("letopis-web", &["letopis-core", "letopis-engine"]),
    (
        "letopis-hub",
        &[
            "letopis-core",
            "letopis-config",
            "letopis-store",
            "letopis-llm",
            "letopis-fetch",
            "letopis-engine",
            "letopis-chat",
            "letopis-vault",
            "letopis-memory",
            "letopis-plugin-sdk",
            "letopis-api",
            "letopis-web",
        ],
    ),
    (
        "letopis",
        &[
            "letopis-core",
            "letopis-config",
            "letopis-hub",
            "letopis-store",
        ],
    ),
    ("letopis-memory", &["letopis-core"]),
    ("letopis-plugin-sdk", &[]),
    ("letopis-finance", &["letopis-plugin-sdk"]),
    ("letopis-testkit", &["letopis-core", "letopis-memory"]),
    ("letopis-client", &[]),
    ("letopis-collect", &["letopis-client"]),
    ("letopis-desk", &["letopis-client"]),
];

/// Crates no other crate may depend on except under [dev-dependencies].
const DEV_ONLY: &[&str] = &["letopis-testkit", "xtask"];

/// Crates the pure core may not depend on (R2), directly.
const CORE_FORBIDDEN: &[&str] = &[
    "tokio",
    "sqlx",
    "reqwest",
    "twilight-gateway",
    "twilight-http",
    "scraper",
];

/// The internal crates the crate named `name` may depend on, or `None` if it is not in the table.
fn allowed_for(name: &str) -> Option<&'static [&'static str]> {
    ALLOWED
        .iter()
        .find(|(crate_name, _)| *crate_name == name)
        .map(|(_, allowed)| *allowed)
}

/// Check every crate against the rules. Each violation becomes one line of text; an empty list
/// means the workspace is clean.
pub fn check(crates: &[CrateInfo]) -> Vec<String> {
    let mut violations = Vec::new();
    // R1 (table): every workspace crate except xtask is listed in ALLOWED.
    for krate in crates {
        if krate.name == "xtask" {
            continue;
        }
        if allowed_for(&krate.name).is_none() {
            violations.push(format!(
                "{} is not listed in the crate table (add it to ARCHITECTURE.md §2 first)",
                krate.name
            ));
        }
    }
    for krate in crates {
        let Some(allowed) = allowed_for(&krate.name) else {
            continue;
        };
        // R1: normal internal dependencies must be a subset of the allowed list. DEV_ONLY crates
        // are skipped here; R4 reports them so a violation is only ever one line.
        for (dep, kind) in &krate.deps {
            if *kind != DepKind::Normal || !dep.starts_with("letopis") {
                continue;
            }
            if DEV_ONLY.contains(&dep.as_str()) {
                continue;
            }
            if !allowed.contains(&dep.as_str()) {
                violations.push(format!(
                    "{} depends on {} (not allowed, R1)",
                    krate.name, dep
                ));
            }
        }
        // R4: DEV_ONLY crates appear only as dev-dependencies.
        for (dep, kind) in &krate.deps {
            if *kind == DepKind::Normal && DEV_ONLY.contains(&dep.as_str()) {
                violations.push(format!(
                    "{} depends on {} as a normal dependency ({} is dev-only, R4)",
                    krate.name, dep, dep
                ));
            }
        }
    }
    // R2: the pure core depends on none of CORE_FORBIDDEN.
    if let Some(core) = crates.iter().find(|krate| krate.name == "letopis-core") {
        for (dep, kind) in &core.deps {
            if *kind == DepKind::Normal && CORE_FORBIDDEN.contains(&dep.as_str()) {
                violations.push(format!("letopis-core depends on {} (forbidden, R2)", dep));
            }
        }
    }
    // R6: every crate opts into the workspace lints.
    for krate in crates {
        if !krate.lints_workspace {
            violations.push(format!(
                "{} has no [lints] workspace = true (R6)",
                krate.name
            ));
        }
    }
    violations
}

/// Build the crate list from cargo metadata: workspace members only, each with its declared
/// dependencies and whether its manifest opts into the workspace lints.
pub fn from_metadata(metadata: &Metadata) -> anyhow::Result<Vec<CrateInfo>> {
    let members: HashSet<&cargo_metadata::PackageId> = metadata.workspace_members.iter().collect();
    let mut crates = Vec::new();
    for package in &metadata.packages {
        if !members.contains(&package.id) {
            continue;
        }
        let manifest = std::fs::read_to_string(&package.manifest_path)
            .with_context(|| format!("reading {}", package.manifest_path))?;
        crates.push(CrateInfo {
            name: package.name.to_string(),
            deps: package
                .dependencies
                .iter()
                .map(|dep| {
                    let kind = match dep.kind {
                        DependencyKind::Development => DepKind::Dev,
                        // Normal, Build and Unknown all link into the crate itself.
                        _ => DepKind::Normal,
                    };
                    (dep.name.clone(), kind)
                })
                .collect(),
            lints_workspace: has_lints_workspace(&manifest),
        });
    }
    crates.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(crates)
}

/// Whether the manifest text contains a `[lints]` section with `workspace = true` (R6).
fn has_lints_workspace(manifest: &str) -> bool {
    let mut in_lints = false;
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_lints = trimmed == "[lints]";
        } else if in_lints && trimmed.starts_with("workspace") {
            let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
            if compact == "workspace=true" {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{CrateInfo, DepKind, check, has_lints_workspace};

    /// A crate with the given deps, lints workspace enabled.
    fn krate(name: &str, deps: &[(&str, DepKind)]) -> CrateInfo {
        CrateInfo {
            name: name.to_string(),
            deps: deps
                .iter()
                .map(|(dep, kind)| (dep.to_string(), *kind))
                .collect(),
            lints_workspace: true,
        }
    }

    /// A small clean workspace: core, store, engine (testkit as a dev dep), hub, the binary.
    fn clean() -> Vec<CrateInfo> {
        vec![
            krate("letopis-core", &[]),
            krate("letopis-store", &[("letopis-core", DepKind::Normal)]),
            krate(
                "letopis-engine",
                &[
                    ("letopis-core", DepKind::Normal),
                    ("letopis-testkit", DepKind::Dev),
                ],
            ),
            krate(
                "letopis-hub",
                &[
                    ("letopis-core", DepKind::Normal),
                    ("letopis-web", DepKind::Normal),
                ],
            ),
            krate(
                "letopis-web",
                &[
                    ("letopis-core", DepKind::Normal),
                    ("letopis-engine", DepKind::Normal),
                ],
            ),
            krate(
                "letopis",
                &[
                    ("letopis-core", DepKind::Normal),
                    ("letopis-hub", DepKind::Normal),
                ],
            ),
        ]
    }

    fn find_mut<'a>(crates: &'a mut [CrateInfo], name: &str) -> &'a mut CrateInfo {
        crates
            .iter_mut()
            .find(|krate| krate.name == name)
            .expect("the clean set contains every crate it names")
    }

    #[test]
    fn clean_workspace_has_no_violations() {
        assert!(check(&clean()).is_empty());
    }

    #[test]
    fn web_depending_on_store_is_one_r1_line() {
        let mut crates = clean();
        find_mut(&mut crates, "letopis-web")
            .deps
            .push(("letopis-store".to_string(), DepKind::Normal));
        assert_eq!(
            check(&crates),
            ["letopis-web depends on letopis-store (not allowed, R1)"]
        );
    }

    #[test]
    fn the_binary_depending_on_web_is_one_r1_line() {
        let mut crates = clean();
        find_mut(&mut crates, "letopis")
            .deps
            .push(("letopis-web".to_string(), DepKind::Normal));
        assert_eq!(
            check(&crates),
            ["letopis depends on letopis-web (not allowed, R1)"]
        );
    }

    #[test]
    fn store_depending_on_llm_is_one_r1_line() {
        let mut crates = clean();
        find_mut(&mut crates, "letopis-store")
            .deps
            .push(("letopis-llm".to_string(), DepKind::Normal));
        assert_eq!(
            check(&crates),
            ["letopis-store depends on letopis-llm (not allowed, R1)"]
        );
    }

    #[test]
    fn dev_only_as_normal_dep_is_r4_and_as_dev_dep_is_fine() {
        let mut crates = clean();
        find_mut(&mut crates, "letopis-engine")
            .deps
            .push(("letopis-testkit".to_string(), DepKind::Normal));
        assert_eq!(
            check(&crates),
            [
                "letopis-engine depends on letopis-testkit as a normal dependency (letopis-testkit is dev-only, R4)"
            ]
        );
        // clean() already carries letopis-testkit as a dev dependency of letopis-engine.
        assert!(check(&clean()).is_empty());
    }

    #[test]
    fn core_depending_on_tokio_is_r2() {
        let mut crates = clean();
        find_mut(&mut crates, "letopis-core")
            .deps
            .push(("tokio".to_string(), DepKind::Normal));
        assert_eq!(
            check(&crates),
            ["letopis-core depends on tokio (forbidden, R2)"]
        );
    }

    #[test]
    fn missing_lints_workspace_is_r6() {
        let mut crates = clean();
        find_mut(&mut crates, "letopis-store").lints_workspace = false;
        assert_eq!(
            check(&crates),
            ["letopis-store has no [lints] workspace = true (R6)"]
        );
    }

    #[test]
    fn unknown_crate_is_reported() {
        let mut crates = clean();
        crates.push(krate("letopis-foo", &[]));
        assert_eq!(
            check(&crates),
            ["letopis-foo is not listed in the crate table (add it to ARCHITECTURE.md §2 first)"]
        );
    }

    #[test]
    fn lints_detection_reads_the_manifest_text() {
        assert!(has_lints_workspace(
            "[package]\nname = \"x\"\n\n[lints]\nworkspace = true\n"
        ));
        // A dependency line that mentions `workspace = true` is not the lints section.
        assert!(!has_lints_workspace(
            "[dependencies]\nanyhow = { workspace = true }\n"
        ));
        assert!(!has_lints_workspace("[package]\nname = \"x\"\n"));
    }
}
