//! The R7 file-size rule (ARCHITECTURE.md §2): the non-test line counter over
//! `crates/*/src` and `xtask/src`, and the violations across the workspace. The
//! crate dependency rules live in [`crate::arch`].

use anyhow::Context;

/// The R7 file-size limit: non-test source files stay at or below this many lines.
pub const MAX_FILE_LINES: usize = 500;

/// Count the non-test lines of a Rust source file: every line except a `#[cfg(test)]`
/// item — the attribute, and the item it applies to. A one-line item (ending at `;`) is
/// skipped as one line; a block item (`mod tests { … }`) is skipped through its closing
/// brace. Comments, string literals (normal and raw) and char literals are lexed with
/// state carried across lines, so braces inside them never count; blank lines and doc
/// comments count.
pub fn non_test_line_count(source: &str) -> usize {
    let mut count = 0;
    let mut lexer = StripState::default();
    let mut pending_cfg_test = false;
    let mut skipping = false;
    let mut depth = 0;
    for line in source.lines() {
        let code = lexer.strip(line);
        let trimmed = code.trim();
        if skipping {
            depth += net_braces(&code);
            if depth <= 0 {
                skipping = false;
            }
            continue;
        }
        if pending_cfg_test {
            if trimmed.is_empty() || trimmed.starts_with("#[") {
                continue; // a blank line or a stacked attribute: still waiting
            }
            pending_cfg_test = false;
            if net_braces(&code) > 0 {
                skipping = true;
                depth = net_braces(&code);
            }
            continue;
        }
        if let Some(after_attr) = trimmed.strip_prefix("#[cfg(test)]") {
            let rest = after_attr.trim();
            if rest.is_empty() {
                pending_cfg_test = true;
            } else if net_braces(rest) > 0 {
                // Attribute and block item share the line: `#[cfg(test)] mod tests {`
                skipping = true;
                depth = net_braces(rest);
            }
            // `#[cfg(test)] use x;` on one line: the whole line is the item, skipped.
            continue;
        }
        count += 1;
    }
    count
}

/// The lexer state carried across lines: block comments and string literals (normal or
/// raw) can span lines in Rust, so stripping has to remember what it was inside of.
#[derive(Debug, Default)]
struct StripState {
    /// Nesting depth of `/* */` comments; Rust block comments nest.
    block_comment_depth: usize,
    /// The string literal in progress: the number of `#` the raw string was opened with
    /// (0 for a normal `"..."` string). `None` outside any string. A string closes on a
    /// `"` followed by exactly that many `#`.
    string: Option<usize>,
}

impl StripState {
    /// One line with comments, string literals and char literals blanked out; code and
    /// braces stay. The state carries across lines.
    fn strip(&mut self, line: &str) -> String {
        let mut out = String::with_capacity(line.len());
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if let Some(hashes) = self.string {
                if c == '\\' && hashes == 0 {
                    chars.next(); // an escape inside a normal string
                } else if c == '"' {
                    let mut closed = true;
                    for _ in 0..hashes {
                        if chars.peek() == Some(&'#') {
                            chars.next();
                        } else {
                            closed = false;
                            break;
                        }
                    }
                    if closed {
                        self.string = None;
                    }
                }
                continue; // string content never carries code
            }
            if self.block_comment_depth > 0 {
                if c == '/' && chars.peek() == Some(&'*') {
                    chars.next();
                    self.block_comment_depth += 1;
                } else if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    self.block_comment_depth -= 1;
                }
                continue;
            }
            match c {
                '/' if chars.peek() == Some(&'/') => break, // line comment: nothing after
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    self.block_comment_depth += 1;
                }
                'r' => {
                    // A raw string (`r"`, `r#"`, `r##"`, …) or a raw identifier (`r#type`).
                    let mut hashes = 0;
                    while chars.peek() == Some(&'#') {
                        chars.next();
                        hashes += 1;
                    }
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        self.string = Some(hashes);
                    } else {
                        out.push('r');
                        for _ in 0..hashes {
                            out.push('#');
                        }
                    }
                }
                '\'' => self.strip_char_or_lifetime(&mut chars, &mut out),
                '"' => self.string = Some(0), // a normal string; raw strings go via 'r'
                _ => out.push(c),
            }
        }
        out
    }

    /// A `'` at the top level: a char literal (`'a'`, `'\''`, `'}'`, `'"'`) is blanked
    /// out whole; a lifetime (`'a`, `'_`) keeps its quote, since it carries no code.
    fn strip_char_or_lifetime(
        &self,
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
        out: &mut String,
    ) {
        let mut looked: Vec<char> = Vec::new();
        let mut is_char = false;
        match chars.peek() {
            Some('\\') => {
                chars.next();
                chars.next(); // the escaped character
                is_char = chars.peek() == Some(&'\'');
            }
            Some(&c) if c != '\'' => {
                chars.next();
                looked.push(c);
                is_char = chars.peek() == Some(&'\'');
            }
            _ => {}
        }
        if is_char {
            chars.next(); // the closing quote
        } else {
            out.push('\'');
            out.extend(looked);
        }
    }
}

/// The net `{` count of a code line: what a `#[cfg(test)]` block's depth follows.
fn net_braces(code: &str) -> i32 {
    let open = i32::try_from(code.matches('{').count()).unwrap_or(i32::MAX);
    let close = i32::try_from(code.matches('}').count()).unwrap_or(i32::MAX);
    open - close
}

/// R7 across the workspace: every `.rs` file under a `src` directory of `crates/` or
/// `xtask/` stays at or below [`MAX_FILE_LINES`] non-test lines, test-support code
/// included. One violation per breaching file, sorted by path; `tests/` directories are
/// not under `src` and never counted.
pub fn file_size_violations(workspace_root: &std::path::Path) -> anyhow::Result<Vec<String>> {
    let mut files = Vec::new();
    collect_rs_files(&workspace_root.join("crates"), &mut files)?;
    collect_rs_files(&workspace_root.join("xtask"), &mut files)?;
    let mut violations = Vec::new();
    for path in files {
        // The `src` filter runs against the path relative to the workspace root, not the
        // absolute one, so a checkout under a directory named `src` does not drag every
        // `tests/` file into the count.
        let Some(relative) = path.strip_prefix(workspace_root).ok() else {
            continue;
        };
        if !is_counted_source(relative) {
            continue;
        }
        let source = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let lines = non_test_line_count(&source);
        if lines > MAX_FILE_LINES {
            violations.push(format!(
                "{} has {lines} non-test lines (R7: at most {MAX_FILE_LINES})",
                relative.display()
            ));
        }
    }
    violations.sort();
    Ok(violations)
}

/// Whether a crate source file, given as a path relative to the workspace root, should be
/// counted: one of its components is `src`. Applied to the relative path (not the absolute
/// one) so a checkout that sits under a directory literally named `src` does not pull
/// `tests/` files into the count.
fn is_counted_source(relative: &std::path::Path) -> bool {
    relative
        .components()
        .any(|component| component.as_os_str() == "src")
}

/// Every `.rs` file under `dir`, recursively. The `src` filter is applied by the caller to
/// the workspace-relative path, not here.
fn collect_rs_files(
    dir: &std::path::Path,
    out: &mut Vec<std::path::PathBuf>,
) -> anyhow::Result<()> {
    let Some(entries) = std::fs::read_dir(dir).ok() else {
        return Ok(()); // no such directory: nothing to check
    };
    let mut entries: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_rs_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{is_counted_source, non_test_line_count};

    #[test]
    fn the_r7_counter_skips_cfg_test_modules() {
        let source = "//! Doc line.\n\nfn code() {\n    let x = 1;\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {\n        assert_eq!(1, 1);\n    }\n}\n";
        // Doc line, blank line, the fn (3 lines), blank line: 6; the test module's
        // attribute and its lines do not count.
        assert_eq!(non_test_line_count(source), 6);
    }

    #[test]
    fn the_r7_counter_ignores_braces_in_strings_and_comments() {
        let source = "fn code() {\n    let s = \"}{\"; // } }\n    let c = '}';\n}\n";
        assert_eq!(non_test_line_count(source), 4);
        // A `#[cfg(test)]` module whose braces are string-shaped still ends correctly.
        let source = "#[cfg(test)]\nmod tests {\n    fn a() {\n        let s = \"}\";\n    }\n}\nfn after() {}\n";
        assert_eq!(non_test_line_count(source), 1);
    }

    #[test]
    fn the_r7_counter_handles_a_block_comment_spanning_lines() {
        let source = "/* a comment\n   with a } brace\n*/\nfn code() {}\n";
        assert_eq!(non_test_line_count(source), 4);
    }

    #[test]
    fn the_r7_counter_nests_block_comments() {
        // Rust block comments nest: the `*/` after "open" only closes the inner one, so
        // the `{` that follows is still inside the comment.
        let source = "#[cfg(test)]\nmod tests {\n    /* /* still open */ { */\n    fn a() {}\n}\nfn after() {}\n";
        assert_eq!(non_test_line_count(source), 1);
    }

    #[test]
    fn the_r7_counter_lexes_raw_strings() {
        let source = r##"fn code() {
    let s = r#"he said "hi" { and } more"#;
    let t = r#"another } raw { string"#;
}
"##;
        assert_eq!(non_test_line_count(source), 4);
        // A raw string inside a skipped test module cannot end the skip early.
        let source = "#[cfg(test)]\nmod tests {\n    fn a() {\n        let s = r#\"} {\"#;\n    }\n}\nfn after() {}\n";
        assert_eq!(non_test_line_count(source), 1);
    }

    #[test]
    fn the_r7_counter_lexes_multiline_strings() {
        // The string spans three lines; the `}` inside it is content, not a brace, so
        // the skipped module ends at its real closing brace and `fn after` counts.
        let source = "#[cfg(test)]\nmod tests {\n    fn a() {\n        let s = \"first\n} not a brace\nsecond\";\n    }\n}\nfn after() {}\n";
        assert_eq!(non_test_line_count(source), 1);
    }

    #[test]
    fn the_r7_counter_lexes_char_literals_and_lifetimes() {
        let source = "fn f<'a>(x: &'a str) -> &'static str {\n    let a = '}';\n    let b = '{';\n    let c = '\"';\n    let d = '\\'';\n    a\n}\n";
        // The fn line, four `let` lines, the body line, the closing brace: 7.
        assert_eq!(non_test_line_count(source), 7);
        // A char literal `'}'` inside a skipped module must not close it early.
        let source = "#[cfg(test)]\nmod tests {\n    fn a() {\n        let c = '}';\n    }\n}\nfn after() {}\n";
        assert_eq!(non_test_line_count(source), 1);
    }

    #[test]
    fn the_r7_counter_skips_only_the_item_a_cfg_test_attribute_applies_to() {
        // The attribute applies to the `use` line (one line, ending at `;`), not to the
        // next block — there is no next block.
        let source = "use std::fmt;\n\n#[cfg(test)]\nuse pretty_assertions::assert_str_eq;\n\nfn code() {}\n";
        assert_eq!(non_test_line_count(source), 4);
        // Attribute and one-line item share the line.
        let source = "#[cfg(test)] use std::fmt::Debug;\n\nfn code() {}\n";
        assert_eq!(non_test_line_count(source), 2);
    }

    #[test]
    fn the_r7_counter_counts_real_code_after_a_midfile_test_module() {
        // The required shape: a `#[cfg(test)] mod tests { … }` in the middle of the file
        // containing a `'{'` char literal and a raw string with a `}`; the real code
        // before and after it must count.
        let source = r##"fn before() {}

#[cfg(test)]
mod tests {
    fn t() {
        let c = '{';
        let r = r#"a " } b"#;
    }
}

fn after() {}
"##;
        // fn before, blank, blank, fn after: 4.
        assert_eq!(non_test_line_count(source), 4);
    }

    #[test]
    fn the_r7_src_filter_ignores_a_src_directory_above_the_workspace() {
        use std::path::Path;
        // A checkout that sits under a directory literally named `src`: the old filter
        // tested the absolute path, so every file below it "was under src".
        let root = Path::new("/home/dev/src/myproject");
        let counted = |suffix: &str| {
            let path = root.join(suffix);
            let relative = path.strip_prefix(root).unwrap();
            is_counted_source(relative)
        };
        assert!(counted("crates/foo/src/lib.rs"), "a real source counts");
        assert!(
            counted("crates/foo/src/items/read.rs"),
            "nested sources count"
        );
        assert!(counted("xtask/src/arch.rs"), "xtask sources count");
        assert!(
            !counted("crates/foo/tests/bar.rs"),
            "a tests/ file does not, even under /home/dev/src"
        );
        assert!(!counted("crates/foo/build.rs"), "a build script does not");
        assert!(!counted("xtask/benches/b.rs"), "a bench does not");
    }
}
