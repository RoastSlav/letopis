//! The user's standing profile for the HTTP API: a short, capped block built from
//! the me page, with the same bytes for the same page version so a caller's prompt cache
//! holds.

use super::{fence_safe, page};
use crate::deps::Deps;
use crate::error::EngineError;

/// The most blocks the profile holds.
pub const MAX_PROFILE_BLOCKS: usize = 40;
/// The most characters the whole profile text holds.
pub const MAX_PROFILE_CHARS: usize = 2400;

/// Opens the block.
const OPEN: &str = "<letopis-profile>";
/// Closes the block.
const CLOSE: &str = "</letopis-profile>";
/// The fixed line after the opening tag.
const HEADER: &str = "What Letopis knows about the owner (standing facts; Letopis is the source of truth when it disagrees with other memory). Lines marked \"inferred\" are Letopis's own conclusions.";

/// The profile: the me page's version and the text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Profile {
    /// The me page's version; 0 when there is nothing to show.
    pub version: u32,
    /// The fenced text, or `""` when there is nothing to show.
    pub text: String,
    /// How many block lines the text holds.
    pub lines: usize,
}

/// The profile built from the me page: its blocks in page order as `- [Section] text` lines
/// (`(inferred)` after a block Letopis concluded itself), at most [`MAX_PROFILE_BLOCKS`]
/// lines and [`MAX_PROFILE_CHARS`] characters in all. No me page, no blocks, or (for an
/// untrusted client) a `Sensitive` me page gives the empty profile. The text holds no
/// date or time, so one page version always gives the same bytes.
///
/// # Errors
///
/// [`EngineError::Store`] when the store cannot be read.
pub async fn profile(deps: &Deps, trusted: bool) -> Result<Profile, EngineError> {
    let Some(me) = page(deps, None, trusted).await? else {
        return Ok(Profile::default());
    };
    let frame = OPEN.chars().count() + HEADER.chars().count() + CLOSE.chars().count() + 2;
    let mut used = frame;
    let mut lines: Vec<String> = Vec::new();
    'sections: for section in &me.sections {
        for block in &section.blocks {
            let tag = if block.inferred { " (inferred)" } else { "" };
            let line =
                fence_safe(&format!("- [{}] {}{tag}", section.name, block.text)).replace('\n', " ");
            let cost = line.chars().count() + 1;
            if lines.len() == MAX_PROFILE_BLOCKS || used + cost > MAX_PROFILE_CHARS {
                break 'sections;
            }
            used += cost;
            lines.push(line);
        }
    }
    if lines.is_empty() {
        return Ok(Profile::default());
    }
    Ok(Profile {
        version: me.version,
        text: format!("{OPEN}\n{HEADER}\n{}\n{CLOSE}", lines.join("\n")),
        lines: lines.len(),
    })
}
