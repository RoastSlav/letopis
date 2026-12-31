//! String conversions for capture enums stored in the database.

use letopis_core::{
    capture::{CaptureKind, CaptureSource, CaptureStatus},
    error::{DomainError, StoreError},
    item::Sensitivity,
};

/// `CaptureSource` as the database spells it.
pub(super) fn source_to_str(source: CaptureSource) -> &'static str {
    match source {
        CaptureSource::Discord => "discord",
        CaptureSource::Telegram => "telegram",
        CaptureSource::Cli => "cli",
        CaptureSource::Import => "import",
        CaptureSource::Api => "api",
        CaptureSource::ApiNote => "api_note",
        CaptureSource::Plugin => "plugin",
        CaptureSource::App => "app",
    }
}

/// `CaptureSource` from the database.
pub(super) fn source_from_str(s: &str) -> Result<CaptureSource, StoreError> {
    match s {
        "discord" => Ok(CaptureSource::Discord),
        "telegram" => Ok(CaptureSource::Telegram),
        "cli" => Ok(CaptureSource::Cli),
        "import" => Ok(CaptureSource::Import),
        "api" => Ok(CaptureSource::Api),
        "api_note" => Ok(CaptureSource::ApiNote),
        "plugin" => Ok(CaptureSource::Plugin),
        "app" => Ok(CaptureSource::App),
        other => Err(StoreError::Invalid(DomainError::invalid(
            "source",
            format!("unknown capture source {other:?}"),
        ))),
    }
}

/// `CaptureKind` as the database spells it.
pub(super) fn kind_to_str(kind: CaptureKind) -> &'static str {
    match kind {
        CaptureKind::Text => "text",
        CaptureKind::Voice => "voice",
        CaptureKind::Image => "image",
    }
}

/// `CaptureKind` from the database.
pub(super) fn kind_from_str(s: &str) -> Result<CaptureKind, StoreError> {
    match s {
        "text" => Ok(CaptureKind::Text),
        "voice" => Ok(CaptureKind::Voice),
        "image" => Ok(CaptureKind::Image),
        other => Err(StoreError::Invalid(DomainError::invalid(
            "kind",
            format!("unknown capture kind {other:?}"),
        ))),
    }
}

/// `CaptureStatus` as the database spells it.
pub(super) fn status_to_str(status: CaptureStatus) -> &'static str {
    match status {
        CaptureStatus::Pending => "pending",
        CaptureStatus::Enriched => "enriched",
        CaptureStatus::Filed => "filed",
        CaptureStatus::Checked => "checked",
        CaptureStatus::Failed => "failed",
    }
}

/// `CaptureStatus` from the database.
pub(super) fn status_from_str(s: &str) -> Result<CaptureStatus, StoreError> {
    match s {
        "pending" => Ok(CaptureStatus::Pending),
        "enriched" => Ok(CaptureStatus::Enriched),
        "filed" => Ok(CaptureStatus::Filed),
        "checked" => Ok(CaptureStatus::Checked),
        "failed" => Ok(CaptureStatus::Failed),
        other => Err(StoreError::Invalid(DomainError::invalid(
            "status",
            format!("unknown capture status {other:?}"),
        ))),
    }
}

/// `Sensitivity` as the database spells it (also used by the model-call log).
pub(crate) fn sensitivity_to_str(sensitivity: Sensitivity) -> &'static str {
    match sensitivity {
        Sensitivity::Normal => "normal",
        Sensitivity::Sensitive => "sensitive",
    }
}

/// `Sensitivity` from the database.
pub(crate) fn sensitivity_from_str(s: &str) -> Result<Sensitivity, StoreError> {
    match s {
        "normal" => Ok(Sensitivity::Normal),
        // `local_only` is the old spelling (dumps from before).
        "sensitive" | "local_only" => Ok(Sensitivity::Sensitive),
        other => Err(StoreError::Invalid(DomainError::invalid(
            "sensitivity",
            format!("unknown sensitivity {other:?}"),
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_source_round_trips_through_its_database_spelling() {
        for source in [
            CaptureSource::Discord,
            CaptureSource::Telegram,
            CaptureSource::Cli,
            CaptureSource::Import,
            CaptureSource::Api,
            CaptureSource::ApiNote,
            CaptureSource::App,
        ] {
            assert_eq!(source_from_str(source_to_str(source)).unwrap(), source);
        }
        assert_eq!(source_to_str(CaptureSource::Api), "api");
        assert_eq!(source_to_str(CaptureSource::ApiNote), "api_note");
        assert_eq!(source_to_str(CaptureSource::App), "app");
    }

    #[test]
    fn sensitivity_reads_both_spellings_and_writes_the_new_one() {
        assert_eq!(
            sensitivity_from_str("sensitive").unwrap(),
            Sensitivity::Sensitive
        );
        assert_eq!(
            sensitivity_from_str("local_only").unwrap(),
            Sensitivity::Sensitive
        );
        assert_eq!(sensitivity_to_str(Sensitivity::Sensitive), "sensitive");
        assert!(sensitivity_from_str("nonsense").is_err());
    }
}
