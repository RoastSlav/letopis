//! The night's report: stored as JSON under `dream:report:<date>` in `kv`, the
//! newest [`RETAINED_REPORTS`] kept, older ones deleted. The morning notes read it.

use crate::deps::Deps;
use crate::dream::gate::GateCounts;
use crate::dream::grades::Grade;
use crate::dream::run::ModuleEntry;
use crate::error::EngineError;
use jiff::{Timestamp, civil::Date};
use serde::{Deserialize, Serialize};

/// The kv key prefix of the night reports.
pub const REPORT_PREFIX: &str = "dream:report:";
/// How many newest night reports are kept; older ones are deleted.
pub const RETAINED_REPORTS: usize = 14;

/// One night's dream report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DreamReport {
    /// The night's date.
    pub date: Date,
    /// When the run started.
    pub started: Timestamp,
    /// Whether the wake gate found nothing: no module ran, the night was quiet.
    pub quiet: bool,
    /// What the wake gate counted (all zero on a quiet night).
    pub gate: GateCounts,
    /// Each module's line, in the order they ran.
    pub modules: Vec<ModuleEntry>,
    /// The grades the grader module stored: weak evidence, aggregated
    /// from the module entries. Empty when the grader did not run or stored
    /// nothing. The morning notes show them only when the average is below 3.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grades: Vec<Grade>,
}

impl DreamReport {
    /// A quiet night's report: the gate found nothing, no module ran.
    pub fn quiet(date: Date, started: Timestamp) -> Self {
        Self {
            date,
            started,
            quiet: true,
            gate: GateCounts::default(),
            modules: Vec::new(),
            grades: Vec::new(),
        }
    }

    /// A report for a night that woke: the gate's counts and the modules' lines.
    /// The grades aggregate from the module entries: only the grader
    /// module carries any.
    pub fn woke(
        date: Date,
        started: Timestamp,
        gate: GateCounts,
        modules: Vec<ModuleEntry>,
    ) -> Self {
        let grades = modules
            .iter()
            .flat_map(|module| module.grades.clone())
            .collect();
        Self {
            date,
            started,
            quiet: false,
            gate,
            modules,
            grades,
        }
    }
}

/// Stores the report under `dream:report:<date>` and keeps only the newest
/// [`RETAINED_REPORTS`]: the keys sort chronologically (ISO dates), so the oldest over
/// the limit are deleted.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the report cannot be serialized (a bug: every field is
/// plain data); [`EngineError::Store`] when a kv write fails.
pub async fn save(deps: &Deps, report: &DreamReport) -> Result<(), EngineError> {
    let key = format!("{REPORT_PREFIX}{}", report.date);
    let value = serde_json::to_value(report)
        .map_err(|e| EngineError::Invalid(format!("the dream report is not serializable: {e}")))?;
    deps.store.kv_set(&key, &value).await?;
    let mut keys = deps.store.kv_keys(REPORT_PREFIX).await?;
    if keys.len() > RETAINED_REPORTS {
        let drop = keys.len() - RETAINED_REPORTS;
        for old in keys.drain(..drop) {
            deps.store.kv_delete(&old).await?;
        }
    }
    Ok(())
}
