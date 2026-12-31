//! Reading back a capture the API wrote: its status and the items it filed.

use letopis_core::capture::{CaptureSource, CaptureStatus};
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::item::ItemStatus;
use letopis_core::ports::ItemQuery;

use super::{visible, visible_projects};
use crate::deps::Deps;
use crate::error::EngineError;
use crate::item_line::item_line;

/// A capture as the API shows it.
#[derive(Debug, Clone)]
pub struct CaptureView {
    /// Where processing stands.
    pub status: CaptureStatus,
    /// The last processing error, when there is one.
    pub error: Option<String>,
    /// The items it filed that this client may see, each with its line.
    pub items: Vec<(ItemId, String)>,
}

/// One capture by id, for captures the API wrote (`Api`, `ApiNote`). `None` for an unknown
/// id and for any other source: chat captures are not exposed. Removed items, and for an
/// untrusted client `Sensitive` ones, are left out of `items`.
///
/// # Errors
///
/// [`EngineError::Store`] when the store cannot be read.
pub async fn capture(
    deps: &Deps,
    id: CaptureId,
    trusted: bool,
) -> Result<Option<CaptureView>, EngineError> {
    let Some(capture) = deps.store.capture(id).await? else {
        return Ok(None);
    };
    if !matches!(
        capture.input.source,
        CaptureSource::Api | CaptureSource::ApiNote
    ) {
        return Ok(None);
    }
    let found = deps
        .store
        .list_items(&ItemQuery {
            capture: Some(id),
            include_closed: true,
            ..Default::default()
        })
        .await?;
    let items: Vec<_> = found
        .into_iter()
        .filter(|item| item.status != ItemStatus::Removed && visible(item, trusted))
        .collect();
    let projects = visible_projects(deps, &items, trusted).await?;
    let tz = deps.clock.time_zone();
    Ok(Some(CaptureView {
        status: capture.status,
        error: capture.error,
        items: items
            .iter()
            .map(|item| (item.id, item_line(item, &projects, &tz)))
            .collect(),
    }))
}
