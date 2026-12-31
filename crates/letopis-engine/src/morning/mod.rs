//! The morning message: today's anchors, once a day, to the user's
//! channel and — when a notifier is set — as an ntfy push. Time words create anchors;
//! this is where they come back in the morning. The message also carries
//! the **Overnight** section (last night's dream report, the proposals waiting, the
//! budget warning) and queues the proposal cards as their own jobs. It also carries
//! the dates that come back: a **due-day** line on the day itself and a
//! **Coming up** section for the ones inside their lead window, once each, and the
//! **Warranty ending soon** section: the Things whose warranty ends
//! within 30 days, mentioned once per Thing. The review's stopped subjects ride an
//! "I stopped asking about" line, once per stop.

mod bullets;
mod first_message;
pub(crate) mod kv;
mod overnight;
mod recurring;
mod stopped;
mod warranty;

pub use first_message::maybe_enqueue_first_message;

use crate::anchors::anchors_today;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::focus::{DEFAULT_DAYS, FocusSignal, Ranked, rank, waiting_met};
use crate::home::send_home;
use crate::worker::{JobFailure, JobHandler};
use async_trait::async_trait;
use jiff::civil::Date;
use letopis_core::chat::{Button, ChannelRef, Outbound, Push, PushPriority};
use letopis_core::ids::ItemId;
use letopis_core::item::Sensitivity;
use letopis_core::job::Job;

/// The most anchor lines the message shows; past that, "…and N more".
const MAX_LINES: usize = 7;
/// Longest one line may be: short chat status lines are capped at 200 characters (R13).
const LINE_CAP: usize = 200;
/// The greeting every morning message starts with.
const GREETING: &str = "Good morning. ";
/// The header the anchor lines ride under.
const TODAY: &str = "**Today**";
/// The header the recurring dates inside their lead window ride under.
const COMING_UP: &str = "**Coming up**";
/// The header the warranty lines ride under.
const WARRANTY: &str = "**Warranty ending soon**";
/// The `kv` key prefix of the morning send times: `morning:sent:<date>`
/// — when the message actually went out, so the budget echo's window starts there and
/// not at the configured time.
pub(crate) const SENT_PREFIX: &str = "morning:sent:";
/// The `kv` key prefix of the morning run records: `morning:ran:<date>` —
/// written whether or not the morning sent anything, so the proposals job can
/// go out after a quiet morning instead of waiting for a send that never comes.
pub(crate) const RAN_PREFIX: &str = "morning:ran:";
/// How many newest send/run records are kept; older ones are deleted (the budget
/// echo reads yesterday's send), like the night reports.
const RETAINED_SEND_TIMES: usize = 14;

/// One morning message, as it goes out: the chat text and the push lines.
#[derive(Debug, Clone, PartialEq)]
pub struct MorningMessage {
    /// The full text — the header, the bullet lines, the "Coming up" section,
    /// the warranty section, the stopped line and the Overnight section — for the
    /// chat message.
    pub text: String,
    /// Today's bullet lines alone (the anchors and the due-day recurring dates,
    /// including "…and N more"), as they appear in `text`. Empty when the
    /// message is the "Coming up" or Overnight section only.
    pub lines: Vec<String>,
    /// The ntfy push body's lines: the bullet lines without the `Sensitive` items
    /// (sensitive data never leaves; ntfy may be a public server), plus a
    /// "+N private" line when any were left out, plus the Overnight section's
    /// main line — counts only, never proposal titles or summaries.
    pub push_lines: Vec<String>,
    /// The recurring pairs the message showed and the send marks announced:
    /// `(item, next occurrence)` for every "Coming up"
    /// line, soonest first — exactly what the message showed, not a fresh
    /// collection. Empty when the message has no "Coming up" section; the
    /// due-day bullets need no key (their occurrence is today and never comes
    /// back twice).
    pub shown: Vec<(ItemId, Date)>,
    /// The warranty pairs the message showed and the send marks mentioned:
    /// `(thing, warranty end)` for every "Warranty ending soon" line,
    /// soonest first — exactly what the message showed, not a fresh collection.
    /// Empty when the message has no warranty section.
    pub warranty_shown: Vec<(ItemId, Date)>,
    /// The stops the message showed and the send marks announced:
    /// `(item, stop start)` for every name in the "I stopped asking about" line,
    /// sorted by title — exactly the stops the line named, not a fresh collection
    /// and not the ones left for a later morning. Empty when the message has no
    /// such line.
    pub stopped_shown: Vec<(ItemId, Date)>,
    /// The buttons the message carries: one "Undo tidy" for the night's tidy run when
    /// the Overnight section reports it. Empty otherwise.
    pub buttons: Vec<Button>,
}

/// The morning message: the anchors due today, ranked by the real reasons
/// ([`rank`](crate::focus::rank)), at most [`MAX_LINES`] lines; the dates that come
/// back — a due-day bullet and a "Coming up" section for the lead window —;
/// and the Overnight section.
pub struct Morning {
    deps: Deps,
}

impl Morning {
    /// A morning-message service over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// Today's message as it goes out, or `None` when nothing is due and the Overnight
    /// section has nothing to say (a morning without anchors but with something
    /// overnight is still a morning). The dates that come back ride along: a
    /// due-day bullet on the day itself, and a **Coming up** section for the ones
    /// inside their lead window that no earlier morning announced. The warranties
    /// ending within 30 days ride a **Warranty ending soon** section, once
    /// each per Thing.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] with any store failure while reading.
    pub async fn render(&self, today: Date) -> Result<Option<MorningMessage>, EngineError> {
        let anchors = anchors_today(&self.deps, today).await?;
        let recurring = recurring::collect(&self.deps, today).await?;
        let warranty = warranty::collect(&self.deps, today).await?;
        let overnight = overnight::build(&self.deps, today).await?;
        let stopped = stopped::collect(&self.deps).await?;
        let quiet = anchors.is_empty()
            && recurring.is_empty()
            && warranty.is_empty()
            && !overnight.worth_naming
            && stopped.is_empty();
        if quiet {
            return Ok(None);
        }
        // Real reasons only: the message is about the day's anchors, not about focus
        // (ranking older items by focus is the evening review's job). With no focus
        // signal the order is the reason order — overdue, then due today, then the
        // rest — and dormant items stay out; an awake imported item is a normal one
        //. an anchor whose waiting-on condition was met this week
        // says so.
        let mut ranked: Vec<Ranked> = Vec::new();
        if !anchors.is_empty() {
            let waiting = waiting_met(&self.deps, self.deps.clock.now(), DEFAULT_DAYS).await?;
            ranked = rank(anchors, &FocusSignal::default(), today, &waiting);
        }
        // Today's bullets: the ranked anchors, then the recurring dates whose
        // occurrence is today, capped together at [`MAX_LINES`].
        let today_entries: Vec<bullets::Bullet> = ranked
            .iter()
            .map(|item| bullets::Bullet {
                text: bullets::line(item),
                private: item.item.sensitivity == Sensitivity::Sensitive,
            })
            .chain(recurring.due_today.iter().map(|up| bullets::Bullet {
                text: recurring::line(&up.item.title, "(today)", up.ideas_saved),
                private: up.item.sensitivity == Sensitivity::Sensitive,
            }))
            .collect();
        let lines = bullets::capped_lines(&today_entries, MAX_LINES);
        // The "Coming up" section: the recurring dates inside their lead
        // window, once each, soonest first, at most [`recurring::MAX_UPCOMING`].
        let upcoming_entries: Vec<bullets::Bullet> = recurring
            .upcoming
            .iter()
            .map(|up| bullets::Bullet {
                text: recurring::line(
                    &up.item.title,
                    &recurring::days_away(up.next, today),
                    up.ideas_saved,
                ),
                private: up.item.sensitivity == Sensitivity::Sensitive,
            })
            .collect();
        let upcoming_lines = bullets::capped_lines(&upcoming_entries, recurring::MAX_UPCOMING);
        // The recurring pairs the message showed: the
        // "Coming up" lines, exactly the ones capped into the message — the
        // send marks these announced, never a fresh collection, so an item
        // filed after the message went out is still listed the next morning.
        let shown: Vec<(ItemId, Date)> = recurring
            .upcoming
            .iter()
            .take(recurring::MAX_UPCOMING)
            .map(|up| (up.item.id, up.next))
            .collect();
        // The warranty section: the Things whose warranty ends within the
        // window, mentioned once each — the send marks them, and the next morning
        // stays quiet about the same warranty.
        let warranty_entries: Vec<bullets::Bullet> = warranty
            .iter()
            .map(|w| bullets::Bullet {
                text: warranty::line(w, today),
                private: w.private,
            })
            .collect();
        let warranty_lines = bullets::capped_lines(&warranty_entries, warranty::MAX_LINES);
        let warranty_shown: Vec<(ItemId, Date)> = warranty
            .iter()
            .take(warranty::MAX_LINES)
            .map(|w| (w.item_id, w.until))
            .collect();
        // The stopped-asking line: whole titles only, as many as fit. The
        // push carries the subjects that are not sensitive (ntfy may be a
        // public server); the chat message below keeps every one. Only the chat
        // line's stops are marked, so the ones left out are listed on a later morning.
        let stopped_chat = stopped::line(&stopped);
        let stopped_shown: Vec<(ItemId, Date)> = stopped_chat
            .as_ref()
            .map(|line| line.shown.clone())
            .unwrap_or_default();
        let mut push_lines =
            bullets::push_lines(&today_entries, &upcoming_entries, &warranty_entries);
        let stopped_public: Vec<stopped::Stopped> = stopped
            .iter()
            .filter(|stopped| !stopped.private)
            .cloned()
            .collect();
        if let Some(line) = stopped::line(&stopped_public) {
            push_lines.push(line.text);
        }
        // The Overnight section's lines, after the bullets. Without bullets
        // the greeting rides the section's first line; the push carries the section's
        // main line only — counts, never titles or summaries.
        // Blocks, separated by a blank line: each section is a bold header over `- `
        // bullets; the stopped-asking line and the Overnight lines are plain blocks.
        // The greeting leads the first block: on its own line above a header, inline
        // before a plain line.
        let mut blocks: Vec<String> = Vec::new();
        for (header, section) in [
            (TODAY, &lines),
            (COMING_UP, &upcoming_lines),
            (WARRANTY, &warranty_lines),
        ] {
            if !section.is_empty() {
                let mut block = header.to_string();
                for bullet in section {
                    block.push('\n');
                    block.push_str(bullet);
                }
                blocks.push(block);
            }
        }
        // The stopped-asking line: the subjects the review stopped
        // asking about since the last morning, once — no buttons.
        if let Some(line) = &stopped_chat {
            blocks.push(line.text.clone());
        }
        if !overnight.lines.is_empty() {
            blocks.push(overnight.lines.join("\n"));
        }
        let Some(first) = blocks.first() else {
            return Ok(None);
        };
        let greeting = if first.starts_with("**") {
            "Good morning.\n"
        } else {
            GREETING
        };
        let text = format!("{greeting}{}", blocks.join("\n\n"));
        if let Some(push_line) = overnight.push_line {
            push_lines.push(push_line);
        }
        Ok(Some(MorningMessage {
            text,
            lines,
            push_lines,
            shown,
            warranty_shown,
            stopped_shown,
            buttons: overnight.buttons,
        }))
    }

    /// A preview of the morning message addressed to the **first** home channel, or `None`
    /// when nothing is due or the hub knows no home channel. It is a test and inspection
    /// helper: the real send is [`Morning::send`], which goes through `send_home` and falls
    /// back to the later homes.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] with any store failure while reading.
    pub async fn message(&self, today: Date) -> Result<Option<Outbound>, EngineError> {
        let Some(message) = self.render(today).await? else {
            return Ok(None);
        };
        let Some(home) = self.deps.home.first() else {
            tracing::warn!("no home channel; the morning message has nowhere to go");
            return Ok(None);
        };
        let mut outbound = Outbound::text(home.clone(), message.text);
        outbound.buttons = message.buttons;
        Ok(Some(outbound))
    }

    /// Sends today's message to the chat and, when a notifier is set, as an ntfy push. The chat goes first: a chat failure comes back as
    /// [`EngineError::Chat`] — the job handler turns it into a retry — and nothing is
    /// pushed, so a retry never double-pushes. The push only follows a chat that got the
    /// message; a push failure stays logged, not fatal. Then the proposal cards are
    /// queued: one job per card, so a card that fails retries alone and never
    /// resends this message. The cards are queued **whatever** the
    /// message was: a morning with nothing to say is no reason to hold
    /// the user's proposals back. Returns whether the chat got the message.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] with any store failure while reading;
    /// [`EngineError::Chat`] when the chat send failed (nothing was pushed, and no card
    /// was queued).
    pub async fn send(&self, today: Date) -> Result<bool, EngineError> {
        let message = self.render(today).await?;
        let mut sent = false;
        if let Some(message) = &message {
            if self.deps.home.is_empty() {
                tracing::warn!("no home channel; the morning message went out as a push only");
            } else {
                let result = send_home(&*self.deps.chat, &self.deps.home, |home| {
                    outbound_for(home, message)
                })
                .await;
                match result {
                    Ok(_) => sent = true,
                    Err(e) => {
                        tracing::error!(error = %e, "could not send the morning message");
                        return Err(EngineError::Chat(e));
                    }
                }
            }
            // When the message actually went out: the budget echo's
            // window starts here, not at the configured time — a first-message morning
            // at 06:00 tells the next morning that a warning fired at 07:00 has not
            // been shown yet. And the recurring lines the message showed are marked
            // announced — exactly the pairs the message showed,
            // never a fresh collection — so the same occurrence is never listed
            // twice; a send that failed marks nothing, and the retry lists them again.
            if sent {
                self.record_sent(today).await;
                recurring::mark_announced(&self.deps, today, &message.shown).await;
                warranty::mark_mentioned(&self.deps, &message.warranty_shown).await;
                stopped::mark_announced(&self.deps, &message.stopped_shown).await;
            }
            if let Some(notifier) = &self.deps.notifier {
                let push = Push {
                    title: "Today".to_string(),
                    // The push body leaves the sensitive items out and
                    // carries the Overnight section's counts only; the chat
                    // message above keeps everything.
                    body: message.push_lines.join("\n"),
                    priority: PushPriority::Normal,
                };
                if let Err(e) = notifier.push(&push).await {
                    tracing::warn!(error = %e, "could not push the morning message");
                }
            }
        }
        // Record that the morning job ran for this day, whether or not it sent
        // anything. The proposals job waits on this (not on the send) so a quiet
        // morning does not hold proposal cards back.
        self.record_ran(today, sent).await;
        // The proposal cards: queued as their own jobs after the message is out
        // — and when there is no message at all. A card goes out once per
        // offer, so a later morning does not nag. A queueing failure is logged,
        // not fatal — the `proposals` job the dream night queues offers the same cards,
        // and the keys keep them from doubling.
        if let Err(e) = crate::proposals::enqueue_cards(&self.deps).await {
            tracing::warn!(error = %e, "could not queue the proposal cards");
        }
        Ok(sent)
    }

    /// Records when today's morning message went out, under
    /// `morning:sent:<date>`, and keeps only the newest [`RETAINED_SEND_TIMES`]: the
    /// budget echo reads yesterday's to know where its window starts. A failure is
    /// logged, not fatal — the echo falls back to the configured morning time.
    async fn record_sent(&self, today: Date) {
        let now = self.deps.clock.now();
        let key = format!("{SENT_PREFIX}{today}");
        let value = serde_json::Value::String(now.to_string());
        if let Err(e) = self.deps.store.kv_set(&key, &value).await {
            tracing::warn!(error = %e, key, "could not record the morning send time");
            return;
        }
        let mut keys = match self.deps.store.kv_keys(SENT_PREFIX).await {
            Ok(keys) => keys,
            Err(e) => {
                tracing::warn!(error = %e, "could not list the morning send times");
                return;
            }
        };
        if keys.len() > RETAINED_SEND_TIMES {
            let drop = keys.len() - RETAINED_SEND_TIMES;
            for old in keys.drain(..drop) {
                if let Err(e) = self.deps.store.kv_delete(&old).await {
                    tracing::warn!(error = %e, old, "could not delete an old send time");
                }
            }
        }
    }

    /// Records that today's morning job ran, under `morning:ran:<date>`, whether or
    /// not it sent anything. The proposals job waits on this record so a quiet
    /// morning releases the cards instead of making them wait for a send that never
    /// comes. A failure is logged, not fatal.
    async fn record_ran(&self, today: Date, sent: bool) {
        let now = self.deps.clock.now();
        let key = format!("{RAN_PREFIX}{today}");
        let value = serde_json::json!({ "at": now.to_string(), "sent": sent });
        if let Err(e) = self.deps.store.kv_set(&key, &value).await {
            tracing::warn!(error = %e, key, "could not record the morning run");
            return;
        }
        kv::prune_dated_keys(
            &self.deps,
            RAN_PREFIX,
            RETAINED_SEND_TIMES,
            "could not list the morning run records",
            "could not delete an old morning run record",
        )
        .await;
    }
}

/// The chat message for `message`: its text and its buttons.
fn outbound_for(home: &ChannelRef, message: &MorningMessage) -> Outbound {
    let mut outbound = Outbound::text(home.clone(), message.text.clone());
    outbound.buttons = message.buttons.clone();
    outbound
}

#[async_trait]
impl JobHandler for Morning {
    /// Runs the `morning` job: today's message, once a day.
    ///
    /// The day comes from the job's `morning:<date>` key, not from the clock: a
    /// retry after midnight still renders the day it was queued for, so the real day's
    /// job sends that day's anchors and never a double send. A job without a usable key
    /// falls back to the clock's day.
    ///
    /// The dedupe is the job queue's, not this handler's: the scheduler enqueues
    /// `morning:<date>` with that unique key and skips a key the queue has seen in any
    /// state, and the first-message trigger ([`maybe_enqueue_first_message`]) checks
    /// `seen` too before it enqueues. So only one job per day exists, and this handler
    /// runs it. A run that could not read the store is a [`JobFailure::Retry`]; a run
    /// whose chat send failed is a retry too — without a push and without queueing the
    /// cards, so the retry delivers the message instead of losing it — and a run
    /// that sent (or found nothing) completes.
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        let today = crate::worker::key_date(job, "morning:").unwrap_or_else(|| {
            self.deps
                .clock
                .now()
                .to_zoned_datetime(self.deps.clock.time_zone())
                .date()
        });
        match self.send(today).await {
            Ok(_) => Ok(()),
            Err(e) => Err(JobFailure::Retry(e.to_string())),
        }
    }
}
