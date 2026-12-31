//! Helpers shared by the hub's integration tests.
//!
//! The test-database helper lives in the store (`letopis_store::TestDatabase`) — the
//! one crate both sides reach — so this re-export keeps the users unchanged.

pub use letopis_store::TestDatabase;
