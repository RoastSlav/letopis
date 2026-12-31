//! The script's steps: what a day of use looks like in JSON, and the errors of
//! reading one. A step is one of four shapes:
//!
//! - `{"at": "2026-12-13T08:05", "say": "text"}` — the user says something, with
//!   optional `"files": [{"path", "mime", "voice"}]` read from disk at run time;
//! - `{"at": "...", "press": {"msg": 12, "button": "Not now"}}` — a button press on
//!   a recorded message; `{"card": "<text>", "button": "<label>"}` presses the newest
//!   message whose current text contains `<text>` and still carries the button;
//! - `{"at": "...", "command": "undo"}` — a slash command;
//! - `{"at": "...", "until": "2026-12-14T07:00"}` — the clock jumps to the next stop
//!   (the next scheduled time and the earliest queued run), the scheduler queues what
//!   is due and the lanes drain at each stop;
//! - `{"at": "...", "expect": {…}}` — a check of the store and the recorded chat
//!   that never stops the run (see [`Expectation`](super::expect::Expectation));
//! - `{"at": "...", "fault": {"what": "model" | "transcribe" | "chat_send", "times": n}}` —
//!   the next n calls of that port fail with a retryable error (see
//!   [`FaultWhat`](super::fault::FaultWhat)).

use std::path::PathBuf;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde::Deserialize;

use super::expect::Expectation;
use super::fault::FaultWhat;

/// One step of a sim script.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Set the clock, then say `text` as the user, carrying `files`.
    Say {
        /// When it is said (local time).
        at: Timestamp,
        /// The text; empty when files carry it all.
        text: String,
        /// Attachments, read from disk at run time.
        files: Vec<ScriptFile>,
    },
    /// Set the clock, then press a button on a recorded message.
    Press {
        /// When it is pressed (local time).
        at: Timestamp,
        /// Which message: by its number, or by a text its current text contains.
        target: PressTarget,
        /// The button's label.
        button: String,
        /// Whether a missing match is a skip, not an error.
        optional: bool,
    },
    /// Press `button` on up to `max` open cards, newest first.
    AnswerAll {
        /// When it is pressed (local time).
        at: Timestamp,
        /// The button's label.
        button: String,
        /// How many cards to press at most.
        max: usize,
    },
    /// Set the clock, then run the slash command `name`.
    Command {
        /// When it runs (local time).
        at: Timestamp,
        /// The command's name, without the slash.
        name: String,
    },
    /// Move the clock forward up to `until` — jumping to the next scheduled time and
    /// the earliest queued run — queueing what is due and draining the lanes at every
    /// stop; `--quarter-steps` keeps the 15-minute walk.
    Until {
        /// The time to reach (local time).
        until: Timestamp,
    },
    /// Set the clock, then check the store and the recorded chat against `expect`.
    /// The check never stops the run: its result goes to the log and the scorecard.
    Expect {
        /// When it is checked (local time).
        at: Timestamp,
        /// What is checked.
        expect: Expectation,
    },
    /// Set the clock, then make the next `times` calls of `what` fail with a
    /// retryable error. The run carries on; jobs retry as in production.
    Fault {
        /// When it is armed (local time).
        at: Timestamp,
        /// Which port fails.
        what: FaultWhat,
        /// How many calls fail.
        times: usize,
    },
}

impl Step {
    /// The step's kind, as the report and the scorecard name it: "say", "press",
    /// "command", "until", "expect", "fault" or "answer_all".
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Say { .. } => "say",
            Self::Press { .. } => "press",
            Self::AnswerAll { .. } => "answer_all",
            Self::Command { .. } => "command",
            Self::Until { .. } => "until",
            Self::Expect { .. } => "expect",
            Self::Fault { .. } => "fault",
        }
    }
}

/// Which recorded message a `press` step targets.
#[derive(Debug, Clone, PartialEq)]
pub enum PressTarget {
    /// The message with this number.
    Msg(u64),
    /// The newest message whose current text contains this text (case-insensitive).
    Card(String),
}

/// A file a `say` carries: read from disk when the step runs.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptFile {
    /// Where it is on disk.
    pub path: PathBuf,
    /// Its MIME type, as the Discord listener would report it.
    pub mime: String,
    /// A voice message (not just any audio file).
    pub voice: bool,
}

/// What can go wrong with a sim: the config, a step, a file, the guard, the log,
/// the engine.
#[derive(Debug, thiserror::Error)]
pub enum SimError {
    /// The configuration could not be read or is invalid.
    #[error("config: {0}")]
    Config(#[from] letopis_config::ConfigError),
    /// A step is malformed or names something unknown; the step's number is named.
    #[error("step {step}: {message}")]
    Script {
        /// The step's number in the script, 1-based.
        step: usize,
        /// What is wrong.
        message: String,
    },
    /// A file the script or the run names could not be read.
    #[error("reading {path}: {source}")]
    Read {
        /// The file that could not be read.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The `--confirm-db` guard refused the run.
    #[error("refusing to run: {0}")]
    Guard(String),
    /// A folder the sim needs could not be created.
    #[error("creating {path}: {source}")]
    MakeDir {
        /// The folder that could not be created.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The chat log could not be written.
    #[error("chat log: {0}")]
    Chat(#[from] letopis_core::error::ChatError),
    /// A store read the scorecard needs failed.
    #[error("store: {0}")]
    Store(#[from] letopis_core::error::StoreError),
    /// A file the sim writes could not be written.
    #[error("writing {path}: {source}")]
    Write {
        /// The file that could not be written.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The hub could not be built.
    #[error("hub: {0}")]
    Hub(#[from] crate::error::HubError),
    /// The engine failed mid-run.
    #[error("engine: {0}")]
    Engine(#[from] letopis_engine::error::EngineError),
}

/// One step as it is written in the script file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStep {
    /// When the step happens; every step but `until` carries it.
    at: Option<String>,
    /// The time an `until` step reaches.
    until: Option<String>,
    /// The text a `say` step speaks.
    say: Option<String>,
    /// The files a `say` step carries.
    files: Option<Vec<RawFile>>,
    /// The press a `press` step makes.
    press: Option<RawPress>,
    /// The slash command a `command` step runs.
    command: Option<String>,
    /// The check an `expect` step makes.
    expect: Option<RawExpect>,
    /// The fault a `fault` step arms.
    fault: Option<RawFault>,
    /// The answer_all step: press a button on up to max open cards.
    answer_all: Option<RawAnswerAll>,
}

/// One `fault` step: which port fails, how many calls.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFault {
    /// The port that fails: "model", "transcribe" or "chat_send".
    what: String,
    /// How many calls fail.
    times: usize,
}

/// One `answer_all` step: press that button on up to `max` open cards.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAnswerAll {
    /// The button's label.
    button: String,
    /// How many cards to press at most.
    max: usize,
}

/// One `expect` step's check: exactly one of `item`, `said`, `not_said`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExpect {
    /// The title text of the items to look for.
    item: Option<String>,
    /// The item kind, when given.
    kind: Option<String>,
    /// The item status, when given.
    status: Option<String>,
    /// The parent project's title text, when given.
    project: Option<String>,
    /// How many items must match.
    count: Option<u32>,
    /// The text any outbound message must contain.
    said: Option<String>,
    /// The text no outbound message may contain.
    not_said: Option<String>,
    /// When to look from; absent means since the previous expectation.
    since: Option<String>,
}

/// One file of a `say` step.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    /// Where the file is on disk.
    path: String,
    /// Its MIME type.
    mime: String,
    /// A voice message; absent means false.
    #[serde(default)]
    voice: bool,
}

/// The press of a `press` step: a message by number, or by a text its current text
/// contains. Exactly one of `msg` and `card`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPress {
    /// The recorded message's number.
    msg: Option<u64>,
    /// A text the message's current text contains (case-insensitive).
    card: Option<String>,
    /// The button's label.
    button: String,
    /// Whether a missing match is a skip, not an error.
    #[serde(default)]
    optional: bool,
}

/// Parses a script: a JSON array of steps, in order. `tz` turns the local times
/// into instants. A step whose time is before the previous step's time is refused:
/// the clock never moves backward.
///
/// # Errors
///
/// [`SimError::Script`] naming the step when one is malformed, names two actions
/// at once, or steps backward; the step's number is 1-based.
pub fn parse_script(text: &str, tz: &TimeZone) -> Result<Vec<Step>, SimError> {
    let raws: Vec<RawStep> = serde_json::from_str(text).map_err(|e| SimError::Script {
        step: 0,
        message: format!("the script is not a JSON array of steps: {e}"),
    })?;
    let mut steps = Vec::with_capacity(raws.len());
    let mut previous: Option<Timestamp> = None;
    for (index, raw) in raws.into_iter().enumerate() {
        let step = parse_step(raw, tz, index + 1)?;
        let at = step_time(&step);
        if let Some(previous) = previous
            && at < previous
        {
            return Err(SimError::Script {
                step: index + 1,
                message: format!(
                    "the step's time {} is before the previous step's time {}",
                    at, previous
                ),
            });
        }
        previous = Some(at);
        steps.push(step);
    }
    Ok(steps)
}

/// The time a step happens at: its `at`, or an `until`'s target.
fn step_time(step: &Step) -> Timestamp {
    match step {
        Step::Say { at, .. }
        | Step::Press { at, .. }
        | Step::AnswerAll { at, .. }
        | Step::Command { at, .. }
        | Step::Expect { at, .. }
        | Step::Fault { at, .. } => *at,
        Step::Until { until } => *until,
    }
}

/// One step's parse: exactly one action, its time, its fields.
fn parse_step(raw: RawStep, tz: &TimeZone, n: usize) -> Result<Step, SimError> {
    let err = |message: String| SimError::Script { step: n, message };
    let actions = [
        raw.say.is_some(),
        raw.press.is_some(),
        raw.command.is_some(),
        raw.until.is_some(),
        raw.expect.is_some(),
        raw.fault.is_some(),
        raw.answer_all.is_some(),
    ];
    if actions.iter().filter(|used| **used).count() != 1 {
        return Err(err(
            "a step carries exactly one of say, press, answer_all, command, until, expect, fault"
                .to_string(),
        ));
    }
    if let Some(until) = raw.until {
        let until = parse_at(&until, tz).map_err(err)?;
        return Ok(Step::Until { until });
    }
    let at = parse_at(raw.at.as_deref().unwrap_or(""), tz).map_err(err)?;
    if let Some(fault) = raw.fault {
        let what = FaultWhat::parse(&fault.what).map_err(err)?;
        return Ok(Step::Fault {
            at,
            what,
            times: fault.times,
        });
    }
    if let Some(answer_all) = raw.answer_all {
        return Ok(Step::AnswerAll {
            at,
            button: answer_all.button,
            max: answer_all.max,
        });
    }
    if let Some(expect) = raw.expect {
        return Ok(Step::Expect {
            at,
            expect: parse_expect(expect, tz).map_err(err)?,
        });
    }
    if let Some(text) = raw.say {
        let mut files = Vec::new();
        for file in raw.files.unwrap_or_default() {
            files.push(ScriptFile {
                path: PathBuf::from(file.path),
                mime: file.mime,
                voice: file.voice,
            });
        }
        return Ok(Step::Say { at, text, files });
    }
    if let Some(press) = raw.press {
        let target = match (press.msg, press.card) {
            (Some(msg), None) => PressTarget::Msg(msg),
            (None, Some(card)) => PressTarget::Card(card),
            _ => {
                return Err(err(
                    "a press carries exactly one of msg and card".to_string()
                ));
            }
        };
        return Ok(Step::Press {
            at,
            target,
            button: press.button,
            optional: press.optional,
        });
    }
    Ok(Step::Command {
        at,
        name: raw.command.unwrap_or_default(),
    })
}

/// One `expect` step's check: exactly one of item, said, not_said; its kind, status
/// and since parse here, so a bad value names the step.
fn parse_expect(raw: RawExpect, tz: &TimeZone) -> Result<Expectation, String> {
    let forms = [
        raw.item.is_some(),
        raw.said.is_some(),
        raw.not_said.is_some(),
    ];
    if forms.iter().filter(|used| **used).count() != 1 {
        return Err("an expect carries exactly one of item, said, not_said".to_string());
    }
    let since = raw
        .since
        .as_deref()
        .map(|since| parse_at(since, tz))
        .transpose()?;
    if let Some(text) = raw.item {
        let kind = raw
            .kind
            .as_deref()
            .map(letopis_core::item::ItemKind::parse)
            .transpose()
            .map_err(|e| e.to_string())?;
        let status = raw
            .status
            .as_deref()
            .map(letopis_core::item::ItemStatus::parse)
            .transpose()
            .map_err(|e| e.to_string())?;
        return Ok(Expectation::Item {
            text,
            kind,
            status,
            project: raw.project,
            count: raw.count,
        });
    }
    if let Some(text) = raw.said {
        return Ok(Expectation::Said { text, since });
    }
    Ok(Expectation::NotSaid {
        text: raw.not_said.unwrap_or_default(),
        since,
    })
}

/// A local time ("2026-12-13T08:05") in `tz`, as an instant.
fn parse_at(text: &str, tz: &TimeZone) -> Result<Timestamp, String> {
    let datetime = text
        .parse::<DateTime>()
        .map_err(|e| format!("\"{text}\" is not a local time like 2026-12-13T08:05: {e}"))?;
    tz.to_timestamp(datetime)
        .map_err(|e| format!("\"{text}\" cannot be expressed in the time zone: {e}"))
}
