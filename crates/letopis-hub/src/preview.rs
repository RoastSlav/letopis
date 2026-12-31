//! `letopis preview`: what the user would see, with no model calls. The picking paths
//! (the evening review, the morning, the proposal cards, tonight's page candidates) need
//! no model, so they can be measured on a copy of the live database for free.

use crate::build::Hub;
use crate::clock::SimClock;
use crate::error::HubError;
use crate::null_chat::NullChat;
use crate::sim::check_database;
use async_trait::async_trait;
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use letopis_core::error::ModelError;
use letopis_core::ids::ItemId;
use letopis_core::model::{ModelRequest, ModelResponse, ProviderStatus};
use letopis_core::ports::Models;
use letopis_engine::deps::Deps;
use letopis_engine::dream::pages;
use letopis_engine::morning::Morning;
use letopis_engine::{proposals, review};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A model port that refuses every call and counts them: a preview that reaches it has
/// a picking path that needs a model, which is a bug the user must hear about.
#[derive(Debug, Default)]
pub struct NoModels {
    calls: AtomicUsize,
}

impl NoModels {
    /// A model port with no calls counted yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many calls were attempted so far.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Models for NoModels {
    /// Counts the call and refuses it with the "unavailable" error, naming the role.
    async fn complete(&self, request: ModelRequest) -> Result<ModelResponse, ModelError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ModelError::Unavailable {
            tried: vec![format!(
                "{}: preview makes no model calls",
                request.role.as_str()
            )],
            retry_at: None,
            backed_off: false,
        })
    }

    /// No providers are configured here.
    async fn status(&self) -> Vec<ProviderStatus> {
        Vec::new()
    }
}

/// What `letopis preview` prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewWhat {
    /// The evening review's cards and whether it would send.
    Review,
    /// The morning message.
    Morning,
    /// The proposal cards the next morning would offer.
    Cards,
    /// Tonight's page candidates.
    Pages,
}

impl PreviewWhat {
    /// Every section, in the order `preview all` prints them.
    pub const ALL: [PreviewWhat; 4] = [Self::Review, Self::Morning, Self::Cards, Self::Pages];

    /// The section's name in the output.
    pub fn name(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Morning => "morning",
            Self::Cards => "cards",
            Self::Pages => "pages",
        }
    }
}

/// One section of the preview as plain text, read-only, ending with `model calls: N`
/// (the calls `models` counted so far). `deps` must carry `models` as its model port
/// for the count to mean anything; the clock is `deps.clock`.
///
/// # Errors
///
/// [`HubError::Engine`] with any failure of the picking path it runs.
pub async fn preview(
    deps: &Deps,
    models: &NoModels,
    what: PreviewWhat,
) -> Result<String, HubError> {
    let mut out = format!("== {} ==\n", what.name());
    match what {
        PreviewWhat::Review => review(deps, &mut out).await?,
        PreviewWhat::Morning => morning(deps, &mut out).await?,
        PreviewWhat::Cards => cards(deps, &mut out).await?,
        PreviewWhat::Pages => pages(deps, &mut out).await?,
    }
    out.push_str(&format!("model calls: {}\n", models.calls()));
    Ok(out)
}

/// The review: each picked card, then whether the review would send.
async fn review(deps: &Deps, out: &mut String) -> Result<(), HubError> {
    let now = deps.clock.now();
    let cards = review::pick(deps, now).await?;
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    let titles: BTreeMap<ItemId, String> = deps
        .store
        .items_by_id(&ids)
        .await?
        .into_iter()
        .map(|item| (item.id, item.title))
        .collect();
    for (n, card) in cards.iter().enumerate() {
        let title = titles
            .get(&card.item)
            .map_or("(unknown item)", String::as_str);
        out.push_str(&format!("{}. [{}] {title}\n", n + 1, card.surface.as_str()));
        for line in card.text.lines() {
            out.push_str(&format!("     {line}\n"));
        }
    }
    let sent = review::cards_to_send(cards.clone());
    if sent.is_empty() {
        out.push_str(&format!(
            "the review would not send ({} picked, review cards need at least {})\n",
            cards.len(),
            review::MIN_CARDS
        ));
    } else {
        out.push_str(&format!(
            "the review would send {} of {} picked cards\n",
            sent.len(),
            cards.len()
        ));
    }
    Ok(())
}

/// The morning message text for the clock's day, or `(no morning)`.
async fn morning(deps: &Deps, out: &mut String) -> Result<(), HubError> {
    let today = deps.clock.today();
    match Morning::new(deps.clone()).render(today).await? {
        Some(message) => {
            out.push_str(&message.text);
            out.push('\n');
        }
        None => out.push_str("(no morning)\n"),
    }
    Ok(())
}

/// The proposal cards the next morning would offer, then how many are offerable.
async fn cards(deps: &Deps, out: &mut String) -> Result<(), HubError> {
    for (n, (proposal, _key)) in proposals::next_offers(deps).await?.iter().enumerate() {
        out.push_str(&format!(
            "{}. [{}] {} (created {})\n",
            n + 1,
            proposal.kind.as_str(),
            proposal.summary,
            proposal
                .created_at
                .to_zoned_datetime(deps.clock.time_zone())
                .date()
        ));
    }
    let offerable = proposals::open_offerable(deps).await?.len();
    out.push_str(&format!("offerable proposals: {offerable}\n"));
    Ok(())
}

/// Tonight's page candidates, in order, with scope key and item count, then the ones the
/// screening dropped with the reason ("overlaps the page ...", "its page was accepted and
/// undone ..."). No phrasing call.
async fn pages(deps: &Deps, out: &mut String) -> Result<(), HubError> {
    let now = deps.clock.now();
    let candidates = pages::tonight_candidates(deps, now).await?;
    for (n, candidate) in candidates.iter().enumerate() {
        out.push_str(&format!(
            "{}. {} ({} items)\n",
            n + 1,
            candidate.scope.scope_key(),
            candidate.items.len()
        ));
    }
    if candidates.is_empty() {
        out.push_str("(no page candidates)\n");
    }
    for dropped in pages::dropped_candidates(deps, now).await? {
        out.push_str(&format!(
            "dropped: {} ({} items): {}\n",
            dropped.candidate.scope.scope_key(),
            dropped.candidate.items.len(),
            dropped.reason.describe()
        ));
    }
    Ok(())
}

/// What a `letopis preview` run printed and how many model calls its picking paths tried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewReport {
    /// The sections, as plain text.
    pub text: String,
    /// Model calls attempted over the whole run; anything above 0 is a bug in a picking
    /// path, and the command exits 1.
    pub model_calls: usize,
}

/// Why a preview could not run.
#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    /// The configuration could not be read or is invalid.
    #[error("config: {0}")]
    Config(#[from] letopis_config::ConfigError),
    /// The `--confirm-db` guard refused the run.
    #[error(transparent)]
    Guard(#[from] crate::sim::SimError),
    /// `--at` is not a local time the config's zone can express.
    #[error("--at: {0}")]
    At(String),
    /// The hub could not be built, or a picking path failed.
    #[error(transparent)]
    Hub(#[from] HubError),
}

/// A local time like `2026-12-18T19:00` in `tz`, as an instant.
///
/// # Errors
///
/// [`PreviewError::At`] when the text is not a local date and time, or the zone cannot
/// express it.
pub fn parse_at(text: &str, tz: &TimeZone) -> Result<Timestamp, PreviewError> {
    let datetime = text.parse::<DateTime>().map_err(|e| {
        PreviewError::At(format!(
            "\"{text}\" is not a local time like 2026-12-18T19:00: {e}"
        ))
    })?;
    tz.to_timestamp(datetime).map_err(|e| {
        PreviewError::At(format!(
            "\"{text}\" cannot be expressed in the time zone: {e}"
        ))
    })
}

/// Runs the preview sections `what` over the database the config points at, at the local
/// time `at`: refuses unless `confirm_db` names that database, builds the hub read-only
/// (a simulated clock, a null chat, the refusing models, no embedder, no notifier) and
/// prints each section. Nothing is written.
///
/// # Errors
///
/// [`PreviewError`] when the config, the guard, `at` or the hub build fails, or a picking
/// path does.
pub async fn run(
    config_path: &str,
    what: &[PreviewWhat],
    at: &str,
    confirm_db: &str,
) -> Result<PreviewReport, PreviewError> {
    // The guard looks at the bootstrap's database url before anything connects: loading the
    // layered config connects and migrates.
    let bootstrap = letopis_config::load_bootstrap(Path::new(config_path))?;
    check_database(bootstrap.database_url.expose(), confirm_db)?;
    let mut config = crate::settings::load_config(Path::new(config_path))
        .await?
        .config;
    // A copy run never pushes to ntfy, whatever the config carries.
    config.ntfy = None;
    let at = parse_at(at, &config.general.time_zone)?;
    let clock = Arc::new(SimClock::at(config.general.time_zone.clone(), at));
    let models = Arc::new(NoModels::new());
    let wrapped = models.clone();
    let hub = Hub::build_read_only(config, Arc::new(NullChat), clock, move |mut deps| {
        deps.models = wrapped;
        deps.embedder = None;
        deps
    })
    .await?;
    let mut text = String::new();
    for section in what {
        text.push_str(&preview(&hub.deps, &models, *section).await?);
        text.push('\n');
    }
    Ok(PreviewReport {
        text,
        model_calls: models.calls(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::model::Role;

    /// A call is refused with the role in the error, and counted.
    #[tokio::test]
    async fn a_call_is_refused_and_counted() {
        let models = NoModels::new();
        assert_eq!(models.calls(), 0);
        let err = models
            .complete(ModelRequest::new(Role::Chat, "s", "u"))
            .await
            .unwrap_err();
        assert!(matches!(err, ModelError::Unavailable { .. }));
        assert!(err.to_string().contains("chat"), "{err}");
        assert_eq!(models.calls(), 1);
    }

    /// `--at` is a local time in the config's zone: 19:00 in Sofia in December is 17:00 UTC.
    #[test]
    fn at_is_a_local_time_in_the_zone() {
        let tz = TimeZone::get("Europe/Sofia").unwrap();
        let at = parse_at("2026-12-18T19:00", &tz).unwrap();
        assert_eq!(at, letopis_testkit::fixtures::ts("2026-12-18T17:00:00Z"));
        assert!(matches!(
            parse_at("tomorrow", &tz),
            Err(PreviewError::At(_))
        ));
    }
}
