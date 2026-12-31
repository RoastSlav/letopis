//! `letopis trust <provider> [--yes]` and `letopis untrust <provider>`: the one way a
//! model becomes allowed to receive sensitive personal data. The text comes from
//! `letopis_hub::settings_ops`; this file connects and prints.

use letopis_hub::settings_ops;

use crate::settings_cmd::Session;

#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
/// Runs `trust`: without `yes` it prints the warning and writes nothing.
pub async fn trust(config_path: &str, provider: &str, yes: bool) -> anyhow::Result<()> {
    let session = Session::open(config_path).await?;
    let text = settings_ops::trust(
        &session.ctx(),
        provider,
        yes,
        "Re-run with --yes to confirm.",
    )
    .await?;
    println!("{}", text.trim_end());
    Ok(())
}

#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
/// Runs `untrust`.
pub async fn untrust(config_path: &str, provider: &str) -> anyhow::Result<()> {
    let session = Session::open(config_path).await?;
    let text = settings_ops::untrust(&session.ctx(), provider).await?;
    println!("{}", text.trim_end());
    Ok(())
}
