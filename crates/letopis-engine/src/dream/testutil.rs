//! Test-only helpers shared by the dream's tests: the minimal live item the
//! prompt tests build over, in one place instead of one copy per prompt module.
//! Test-only by design: the module compiles under `cfg(test)` only.

use jiff::Timestamp;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Origin, Provenance, Sensitivity};

/// A timestamp from an ISO string.
fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// A minimal live item, which the test then overrides with what it wants to see.
pub fn base_item(kind: ItemKind, title: &str) -> Item {
    Item {
        id: ItemId::new(),
        kind,
        title: title.to_string(),
        body: String::new(),
        url: None,
        price: None,
        status: kind.default_status(),
        strength: None,
        due: None,
        due_time: None,
        acquired: None,
        warranty_until: None,
        repeat: None,
        waiting_on: None,
        aliases: Vec::new(),
        project: None,
        person: None,
        topics: Vec::new(),
        provenance: Provenance::Stated,
        origin: Origin::Said,
        dormant: false,
        dormant_since: None,
        sensitivity: Sensitivity::Normal,
        captures: Vec::new(),
        created_at: ts("2026-12-01T10:00:00Z"),
        updated_at: ts("2026-12-01T10:00:00Z"),
    }
}
