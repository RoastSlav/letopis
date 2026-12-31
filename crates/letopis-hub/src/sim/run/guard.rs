//! The `--confirm-db` guard: the sim refuses to run on a database whose name the
//! owner did not confirm.

use super::super::step::SimError;

/// The database name in a Postgres URL: the last path segment, before any query or
/// fragment. `None` when the URL carries none.
fn database_name(url: &str) -> Option<&str> {
    let (_, after) = url.rsplit_once('/')?;
    let end = after.find(['?', '#']).unwrap_or(after.len());
    let name = &after[..end];
    (!name.is_empty()).then_some(name)
}

/// The `--confirm-db` guard: refuses unless the confirmation equals the name of the
/// database the config points at — against running on the live database by accident.
///
/// # Errors
///
/// [`SimError::Guard`] when the confirmation does not match, or the URL carries no
/// database name to match against.
pub fn check_database(url: &str, confirm_db: &str) -> Result<(), SimError> {
    match database_name(url) {
        Some(name) if name == confirm_db => Ok(()),
        Some(name) => Err(SimError::Guard(format!(
            "--confirm-db says {confirm_db:?}, the config's database is {name:?}; refusing to run"
        ))),
        None => Err(SimError::Guard(
            "the config's database URL carries no database name; refusing to run without \
             --confirm-db matching it"
                .to_string(),
        )),
    }
}
