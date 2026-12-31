//! Contract: plugin approvals, and the `plugin` capture source.

use super::FullStore;
use crate::fixtures::ts;
use letopis_core::ports::PluginApproval;

fn approval(name: &str, hash: &str, at: &str) -> PluginApproval {
    PluginApproval {
        name: name.into(),
        sha256: hash.into(),
        approved_at: ts(at),
    }
}

/// An approval reads back as stored; an unknown plugin has none.
pub async fn approve_then_read(s: &impl FullStore) {
    let a = approval("echo", &"ab".repeat(32), "2026-12-19T10:00:00Z");
    s.put_plugin_approval(&a).await.unwrap();
    assert_eq!(s.plugin_approval("echo").await.unwrap(), Some(a));
    assert_eq!(s.plugin_approval("other").await.unwrap(), None);
}

/// Approving again replaces the hash and the time; there is still one row.
pub async fn approving_again_replaces(s: &impl FullStore) {
    let first = approval("echo", &"aa".repeat(32), "2026-12-19T10:00:00Z");
    let second = approval("echo", &"bb".repeat(32), "2026-12-19T11:00:00Z");
    s.put_plugin_approval(&first).await.unwrap();
    s.put_plugin_approval(&second).await.unwrap();
    assert_eq!(s.plugin_approval("echo").await.unwrap(), Some(second));
    assert_eq!(s.plugin_approvals().await.unwrap().len(), 1);
}

/// `plugin_approvals()` is sorted by name.
pub async fn approvals_are_sorted_by_name(s: &impl FullStore) {
    for name in ["zeta", "alpha", "mid"] {
        let a = approval(name, &"cc".repeat(32), "2026-12-19T10:00:00Z");
        s.put_plugin_approval(&a).await.unwrap();
    }
    let names: Vec<String> = s
        .plugin_approvals()
        .await
        .unwrap()
        .into_iter()
        .map(|a| a.name)
        .collect();
    assert_eq!(names, ["alpha", "mid", "zeta"]);
}
