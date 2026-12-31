//! The retraction: when items die (removed, superseded, undone), the blocks of
//! the standing pages citing them go in code — no model call, and the page never
//! repeats a deleted fact forever.

use super::{PageBlock, PageSection};
use crate::ids::ItemId;
use std::collections::HashSet;

/// What retracting dead items did to a page's sections (pure: no model, no store).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retraction {
    /// The sections after the retraction.
    pub sections: Vec<PageSection>,
    /// Whether a block citing live items too was flagged for the next refresh.
    pub flagged: bool,
}

/// Retracts `dead` items (removed, superseded, undone) from a page's sections: a
/// block whose every cited item is dead goes; a block citing dead items beside live
/// ones is flagged for the next refresh to revise — no model call, the page
/// never repeats a deleted fact forever. `None` when nothing changed.
#[must_use]
pub fn retract(sections: &[PageSection], dead: &HashSet<ItemId>) -> Option<Retraction> {
    let mut out: Vec<PageSection> = Vec::with_capacity(sections.len());
    let mut changed = false;
    let mut flagged = false;
    for section in sections {
        let mut blocks: Vec<PageBlock> = Vec::with_capacity(section.blocks.len());
        for block in &section.blocks {
            let dead_count = block.cited(dead);
            if dead_count == 0 {
                blocks.push(block.clone());
            } else if dead_count == block.based_on.len() {
                changed = true; // every cited item died: the block goes
            } else {
                // Dead items beside live ones: the block stays, flagged for the next
                // refresh to revise or remove.
                let mut block = block.clone();
                if !block.flagged {
                    // A flag-only retraction is still a change: the flag
                    // must reach the page.
                    flagged = true;
                    changed = true;
                }
                block.flagged = true;
                blocks.push(block);
            }
        }
        if blocks.len() != section.blocks.len() {
            changed = true;
        }
        if blocks.is_empty() {
            // A section whose every block died goes with them: an `UpdatePage` never
            // holds an empty section.
            changed = true;
            continue;
        }
        out.push(PageSection {
            name: section.name.clone(),
            blocks,
        });
    }
    if changed {
        Some(Retraction {
            sections: out,
            flagged,
        })
    } else {
        None
    }
}
