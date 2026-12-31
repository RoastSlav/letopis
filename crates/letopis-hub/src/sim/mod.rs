//! `letopis sim`: play days of use on a copy of the database — a moved clock, the
//! owner's messages (text, voice notes, images), button presses, and the nights in
//! between. The script is JSON; every outgoing message is numbered in a log the
//! presses read from ([`RecordingChat`](crate::RecordingChat)); the run never touches
/// the live database without `--confirm-db` saying it means to.
mod expect;
mod fault;
mod run;
mod scorecard;
mod step;
mod timing;

pub use expect::{ExpectOutcome, ExpectResult, Expectation};
pub use fault::{FaultWhat, Faults, FaultyChat, FaultyModels, wrap, wrap_ports};
pub use run::{PressRecord, Report, Sim, check_database, run, run_script};
pub use scorecard::{Scorecard, build};
pub use step::{PressTarget, ScriptFile, SimError, Step, parse_script};
pub use timing::{Timing, TimingModels, wrap_timing};
