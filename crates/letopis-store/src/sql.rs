//! Small SQL-builder helpers the query sites share, so the kind filter and the `LIMIT`
//! are written once.

use letopis_core::item::ItemKind;

/// ` LIMIT n` when `limit` is above 0; `0` means no limit, like every other port.
pub(crate) fn push_limit(qb: &mut sqlx::QueryBuilder<sqlx::Postgres>, limit: u32) {
    if limit > 0 {
        qb.push(" LIMIT ").push_bind(i64::from(limit));
    }
}

/// ` OFFSET n` when `offset` is above 0; Postgres accepts it without a `LIMIT`.
pub(crate) fn push_offset(qb: &mut sqlx::QueryBuilder<sqlx::Postgres>, offset: u32) {
    if offset > 0 {
        qb.push(" OFFSET ").push_bind(i64::from(offset));
    }
}

/// ` AND kind = ANY(…)` with one bound list of kind names (`kind` is a TEXT column);
/// callers only call this when the list is not empty.
pub(crate) fn push_kinds(qb: &mut sqlx::QueryBuilder<sqlx::Postgres>, kinds: &[ItemKind]) {
    let names: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
    qb.push(" AND kind = ANY(").push_bind(names).push(")");
}
