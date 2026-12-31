//! One script step over the sim: `say`, `press`, `command`, `expect`, `fault` and
//! the `until` walk. The walk jumps the clock to the next stop — the next scheduled
//! time and the earliest queued run — ticking and draining both lanes at each;
//! `--quarter-steps` keeps the quarter-hour walk.

use std::sync::atomic::Ordering;

use jiff::{SignedDuration, Timestamp};
use letopis_core::chat::{Command, Inbound, InboundFile, InteractionRef, MessageRef};
use letopis_core::ports::{Clock, InboundHandler};

use crate::scheduler;

use super::walk::{QUARTER_SECS, next_stop};
use super::{PressRecord, Sim};
use crate::sim::expect::{ExpectOutcome, ExpectResult, evaluate};
use crate::sim::step::{PressTarget, SimError, Step};

/// How many settle rounds one `until` stop runs at most: a round that runs a job
/// brings another; past the bound the walk warns and goes on.
const SETTLE_ROUNDS: usize = 20;

/// Prints one expectation's result as a readable line: pass or fail, and what was
/// found.
#[allow(
    clippy::print_stdout,
    reason = "the sim's expect line is the owner's window into the run"
)]
fn print_expect(n: usize, outcome: &ExpectOutcome) {
    println!(
        "sim: expect step {n}: {} — {}",
        if outcome.passed { "pass" } else { "fail" },
        outcome.found
    );
}

/// Runs one step; errors name their step to the caller.
pub(super) async fn run_step(sim: &Sim, step: &Step, n: usize) -> Result<(), SimError> {
    match step {
        Step::Say { at, text, files } => {
            sim.clock.set(*at);
            let channel = sim.home();
            let message = MessageRef {
                channel: channel.clone(),
                id: format!("sim-{}", sim.next_id()),
            };
            let mut attachments = Vec::with_capacity(files.len());
            for file in files {
                let bytes = std::fs::read(&file.path).map_err(|e| SimError::Read {
                    path: file.path.clone(),
                    source: e,
                })?;
                attachments.push(InboundFile {
                    name: file
                        .path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned()),
                    mime: file.mime.clone(),
                    bytes,
                    voice: file.voice,
                    duration_secs: None,
                });
            }
            sim.handler
                .handle(Inbound::Message {
                    channel,
                    message,
                    text: text.clone(),
                    files: attachments,
                    at: sim.clock.now(),
                })
                .await;
            sim.drain(&sim.main).await.map(|_| ())
        }
        Step::Press {
            at,
            target,
            button,
            optional,
        } => {
            sim.clock.set(*at);
            let found = match target {
                PressTarget::Msg(msg) => sim
                    .chat
                    .find_button(*msg, button)
                    .map(|(channel, action)| (channel, *msg, action)),
                PressTarget::Card(text) => sim
                    .chat
                    .find_button_by_text(text, button)
                    .map(|(channel, action, msg)| (channel, msg, action)),
            };
            let Some((channel, msg, action)) = found else {
                if *optional {
                    #[allow(
                        clippy::print_stdout,
                        reason = "the sim prints skipped optional presses"
                    )]
                    {
                        println!("sim: press step {n}: skipped (no match for \"{button}\")");
                    }
                    if let Ok(mut skipped) = sim.skipped_presses.lock() {
                        *skipped += 1;
                    }
                    return Ok(());
                }
                let message = match target {
                    PressTarget::Msg(msg) => {
                        format!("no button \"{button}\" on message {msg} in the log")
                    }
                    PressTarget::Card(text) => format!(
                        "no message whose text contains \"{text}\" still carries \
                             \"{button}\" in the log"
                    ),
                };
                return Err(SimError::Script { step: n, message });
            };
            // The press hit a card: record it for the scorecard's answered count.
            let day = at
                .to_zoned_datetime(sim.clock.time_zone())
                .date()
                .to_string();
            if let Ok(mut presses) = sim.presses.lock() {
                presses.push(PressRecord { day, msg });
            }
            sim.handler
                .handle(Inbound::Button {
                    channel: channel.clone(),
                    message: MessageRef {
                        channel: channel.clone(),
                        id: msg.to_string(),
                    },
                    action,
                    interaction: InteractionRef {
                        id: format!("sim-{}", sim.next_id()),
                        token: "sim".to_string(),
                    },
                })
                .await;
            sim.drain(&sim.main).await.map(|_| ())
        }
        Step::AnswerAll { at, button, max } => {
            sim.clock.set(*at);
            let found = sim.chat.find_buttons_all(button, *max);
            if found.is_empty() {
                #[allow(
                    clippy::print_stdout,
                    reason = "the sim prints when answer_all finds nothing"
                )]
                {
                    println!("sim: answer_all step {n}: no cards with \"{button}\"");
                }
            } else {
                for (channel, action, msg) in found {
                    let day = at
                        .to_zoned_datetime(sim.clock.time_zone())
                        .date()
                        .to_string();
                    if let Ok(mut presses) = sim.presses.lock() {
                        presses.push(PressRecord { day, msg });
                    }
                    sim.handler
                        .handle(Inbound::Button {
                            channel: channel.clone(),
                            message: MessageRef {
                                channel: channel.clone(),
                                id: msg.to_string(),
                            },
                            action,
                            interaction: InteractionRef {
                                id: format!("sim-{}", sim.next_id()),
                                token: "sim".to_string(),
                            },
                        })
                        .await;
                    sim.drain(&sim.main).await?;
                }
            }
            Ok(())
        }
        Step::Command { at, name } => {
            sim.clock.set(*at);
            sim.handler
                .handle(Inbound::Command {
                    channel: sim.home(),
                    command: Command {
                        name: name.clone(),
                        options: Vec::new(),
                    },
                    interaction: InteractionRef {
                        id: format!("sim-{}", sim.next_id()),
                        token: "sim".to_string(),
                    },
                })
                .await;
            sim.drain(&sim.main).await.map(|_| ())
        }
        Step::Expect { at, expect } => {
            sim.clock.set(*at);
            let since = expect
                .since()
                .or(sim.last_expect.lock().ok().and_then(|last| *last))
                .unwrap_or(sim.started_at);
            let outcome = evaluate(expect, &sim.deps, &sim.chat, since).await;
            print_expect(n, &outcome);
            // The result also goes to the JSONL log; a log write that fails is
            // not the run's failure, so it is ignored.
            let _ = sim.chat.log_expect(&format!(
                "step {n}: {} — {} — {}",
                expect.describe(),
                if outcome.passed { "pass" } else { "fail" },
                outcome.found
            ));
            if let Ok(mut results) = sim.expect_results.lock() {
                results.push(ExpectResult {
                    step: n,
                    what: expect.describe(),
                    passed: outcome.passed,
                    found: outcome.found,
                });
            }
            if let Ok(mut last) = sim.last_expect.lock() {
                *last = Some(*at);
            }
            Ok(())
        }
        Step::Fault { at, what, times } => {
            sim.clock.set(*at);
            sim.faults.arm(*what, *times);
            Ok(())
        }
        Step::Until { until } => {
            loop {
                let now = sim.clock.now();
                // Settle where the clock stands: tick and drain both lanes until a
                // full round runs nothing. A dream-lane job queues main-lane work
                // for `now` (tidy and summaries queue the export, the dream run
                // queues the proposal cards), and the main drain has already gone
                // by when the dream lane runs — the next round picks it up.
                // Bounded: a lane that keeps feeding itself gets a warning and
                // the walk goes on.
                let mut rounds = 0;
                loop {
                    rounds += 1;
                    scheduler::tick(
                        &sim.deps,
                        now,
                        &sim.deps.clock.time_zone(),
                        &sim.schedule,
                        &sim.dreaming,
                        &[],
                    )
                    .await;
                    let ran_main = sim.drain(&sim.main).await?;
                    let ran_dream = sim.drain(&sim.dream).await?;
                    if !ran_main && !ran_dream {
                        break;
                    }
                    if rounds >= SETTLE_ROUNDS {
                        tracing::warn!(
                            rounds,
                            "the lanes ran jobs in every settle round; the walk goes on"
                        );
                        break;
                    }
                }
                // The walk is done when the clock has reached (or passed) `until`.
                let Some(remaining_secs) = until.as_second().checked_sub(now.as_second()) else {
                    break;
                };
                if remaining_secs <= 0 {
                    break;
                }
                let target = until_stop(sim, now, *until, remaining_secs).await;
                let Some(moved_secs) = target.as_second().checked_sub(now.as_second()) else {
                    break;
                };
                if moved_secs <= 0 {
                    break;
                }
                sim.until_stops.fetch_add(1, Ordering::Relaxed);
                sim.clock.advance(SignedDuration::from_secs(moved_secs));
            }
            Ok(())
        }
    }
}

/// The next clock stop of an `until` step. `--quarter-steps` walks a quarter
/// hour at a time, the old way; otherwise the clock jumps to the earliest of
/// the `until` time, the next scheduled time ([`next_due_after`](crate::scheduler::next_due_after))
/// and the earliest queued run strictly after `now` (`earliest_run_at_after`,
/// retries included — a stuck job with a past run time hides none of them). A
/// store failure reads as "no queued job": the walk jumps on and the lanes report it.
async fn until_stop(sim: &Sim, now: Timestamp, until: Timestamp, remaining_secs: i64) -> Timestamp {
    if sim.quarter_steps {
        let quarter = SignedDuration::from_secs(QUARTER_SECS.min(remaining_secs));
        return now.checked_add(quarter).unwrap_or(until);
    }
    let mut candidates: Vec<Timestamp> = Vec::new();
    let next = scheduler::next_due_after(
        now,
        &sim.deps.clock.time_zone(),
        &sim.schedule,
        &sim.dreaming,
    );
    candidates.extend(next);
    match sim.deps.store.earliest_run_at_after(now).await {
        Ok(Some(at)) => candidates.push(at),
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(error = %e, "could not read the earliest queued run; the walk jumps past it");
        }
    }
    next_stop(now, until, &candidates)
}
