//! The settings admin port: the settings commands as chat reaches them. Every method
//! returns the reply text the command line would print.

use async_trait::async_trait;

/// The settings could not be read or written (a store failure); the text is for the user.
/// A refused change is not this error: it is an `Ok` reply that says why.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SettingsAdminError(pub String);

/// Reading and changing the settings from chat. The hub implements it over its settings
/// commands; no secret value ever passes through it.
#[async_trait]
pub trait SettingsAdmin: Send + Sync {
    /// The effective settings: one section, or (`None`) the section names with their sizes.
    async fn show(&self, section: Option<&str>) -> Result<String, SettingsAdminError>;
    /// Sets `path` to `value`. A refused change is `Ok` with the refusal text.
    async fn set(&self, path: &str, value: &str) -> Result<String, SettingsAdminError>;
    /// The latest changes, newest first, at most `limit`.
    async fn history(&self, limit: u32) -> Result<String, SettingsAdminError>;
    /// Undoes the change whose id ends with `id`.
    async fn undo(&self, id: &str) -> Result<String, SettingsAdminError>;
    /// Asks the running hub to restart and load the settings.
    async fn apply(&self) -> Result<String, SettingsAdminError>;
    /// Marks a provider trusted with sensitive data. Without `confirmed` nothing is written
    /// and the reply is the warning.
    async fn trust(&self, provider: &str, confirmed: bool) -> Result<String, SettingsAdminError> {
        let _ = (provider, confirmed);
        Ok("Trust is not available here.".to_string())
    }
    /// Marks a provider not trusted with sensitive data.
    async fn untrust(&self, provider: &str) -> Result<String, SettingsAdminError> {
        let _ = provider;
        Ok("Trust is not available here.".to_string())
    }
}
