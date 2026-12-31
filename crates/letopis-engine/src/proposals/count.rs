//! The number of things that wait in the inbox: the open proposals up to
//! [`INBOX_LIMIT`] plus the open asks up to their limit — the same reads
//! [`inbox`](super::view::inbox) and [`open_asks`](crate::review::open_asks) make,
//! with no evidence, no names and no buttons. The menu reads this one number for
//! the Inbox link, reading the ledger once per
//! page for it.
//!
//! The total includes the hidden cards, because `/inbox` shows a line for each.
//! Never a breakdown, never a number of sensitive ones.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::review::listable_asks;

use super::INBOX_LIMIT;
use super::view::INBOX_SCAN;

/// How many things wait in the inbox: the open proposals the inbox lists
/// ([`inbox`](super::view::inbox): every open one and the deferred ones whose
/// week is up, cut to [`INBOX_LIMIT`]) plus the open asks it lists
/// ([`open_asks`](crate::review::open_asks), the filter they share, cut to its
/// limit). One number for the menu — no evidence, no names, no buttons are read.
/// The total includes the hidden cards, because `/inbox` shows a line for each;
/// it is never a breakdown and never a number of sensitive ones.
///
/// # Errors
///
/// [`EngineError::Store`] when the store reads fail.
pub async fn inbox_count(deps: &Deps) -> Result<u32, EngineError> {
    let open = deps
        .store
        .open_proposals(INBOX_SCAN, deps.clock.now())
        .await?;
    let proposals = open.len().min(INBOX_LIMIT as usize) as u32;
    let asks = listable_asks(deps).await?.len() as u32;
    Ok(proposals + asks)
}
