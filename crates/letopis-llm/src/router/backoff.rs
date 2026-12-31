//! The provider back-offs: when a provider is unreachable, timed out or out of quota,
//! the router skips it for a while. A success lifts the back-off; a refusal, bad
//! response or cut-off lifts it too (the next request may be fine).

use std::time::Duration;

use jiff::Timestamp;

use crate::provider::ProviderError;

use super::Router;

/// Out of quota without a retry hint: wait an hour.
const QUOTA_BACKOFF: Duration = Duration::from_secs(3600);
/// The first back-off after an unreachable or timed-out call.
const UNREACHABLE_BACKOFF: Duration = Duration::from_secs(120);
/// The most a doubling back-off grows to.
const MAX_BACKOFF: Duration = Duration::from_secs(1800);

/// Why a provider is being skipped: until when, and how many failures in a row.
#[derive(Debug, Clone, Copy)]
pub(super) struct BackOff {
    /// Until when the provider is skipped.
    pub(super) until: Timestamp,
    /// How many failures in a row (the doubling back-off's base).
    pub(super) failures: u32,
}

impl Router {
    /// When the provider is backed off until, if it still is.
    pub(super) async fn backed_off_until(&self, name: &str) -> Option<Timestamp> {
        let now = self.clock.now();
        let back_offs = self.back_offs.lock().await;
        back_offs
            .get(name)
            .filter(|back_off| back_off.until > now)
            .map(|back_off| back_off.until)
    }

    /// The earliest time any of these providers comes back from a back-off, if any is backed off.
    pub(super) async fn earliest_retry_at(&self, names: &[String]) -> Option<Timestamp> {
        let now = self.clock.now();
        let back_offs = self.back_offs.lock().await;
        names
            .iter()
            .filter_map(|name| back_offs.get(name))
            .filter(|back_off| back_off.until > now)
            .map(|back_off| back_off.until)
            .min()
    }

    /// A failure sets (or lifts) the back-off.
    pub(super) async fn set_back_off(&self, name: &str, error: &ProviderError) {
        let now = self.clock.now();
        let mut back_offs = self.back_offs.lock().await;
        match error {
            ProviderError::OutOfQuota { retry_after_secs } => {
                let secs = retry_after_secs.unwrap_or(QUOTA_BACKOFF.as_secs());
                back_offs.insert(
                    name.to_string(),
                    BackOff {
                        until: later_by(now, secs),
                        failures: 0,
                    },
                );
            }
            ProviderError::Unreachable(_) | ProviderError::Timeout => {
                let entry = back_offs.entry(name.to_string()).or_insert(BackOff {
                    until: now,
                    failures: 0,
                });
                entry.failures = entry.failures.saturating_add(1);
                // Two minutes, doubling on each consecutive failure, up to half an hour.
                let doubling = 2u64
                    .checked_pow(entry.failures.saturating_sub(1))
                    .unwrap_or(u64::MAX);
                let secs = UNREACHABLE_BACKOFF
                    .as_secs()
                    .saturating_mul(doubling)
                    .min(MAX_BACKOFF.as_secs());
                entry.until = later_by(now, secs);
            }
            // Refused, BadResponse and CutOff: no back-off, the next request may be
            // fine — a cut-off answer means the limit was too small, not the provider
            // is down.
            ProviderError::Refused(_)
            | ProviderError::BadResponse(_)
            | ProviderError::CutOff { .. } => {
                back_offs.remove(name);
            }
        }
    }

    /// A success lifts any back-off.
    pub(super) async fn clear_back_off(&self, name: &str) {
        self.back_offs.lock().await.remove(name);
    }
}

/// `now` plus `secs`, kept inside jiff's range (a nonsense huge wait simply does not
/// move the time).
fn later_by(now: Timestamp, secs: u64) -> Timestamp {
    let Ok(secs) = i64::try_from(secs) else {
        return now;
    };
    let seconds = now.as_second().saturating_add(secs);
    Timestamp::from_second(seconds).unwrap_or(now)
}
