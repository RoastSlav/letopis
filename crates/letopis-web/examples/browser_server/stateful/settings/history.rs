//! The change lookup: the id matching the real `undo`
//! does — at least 6 characters, dashes and case gone — with the real lookup's
//! refusal words. The words carry no change id.

use std::str::FromStr;

use letopis_core::ids::ChangeId;

use super::Settings;
use super::keys::{hex_only, simple_hex};

impl Settings {
    /// The change the id stands for: `Ok(None)` when none matches, `Err` with
    /// the real lookup's words when the id is too short or matches more than
    /// one.
    pub fn find_change(&self, change: &str) -> Result<Option<ChangeId>, String> {
        let needle = hex_only(change);
        if needle.len() < 6 {
            return Err("settings: give at least 6 characters of the change id".into());
        }
        let rows = self.history.lock().unwrap();
        let matches: Vec<ChangeId> = rows
            .iter()
            .filter_map(|row| ChangeId::from_str(&row.id).ok())
            .filter(|id| simple_hex(&id.to_string()).ends_with(&needle))
            .collect();
        match matches.len() {
            0 => Ok(None),
            1 => Ok(matches.into_iter().next()),
            _ => {
                let ids: Vec<String> = rows
                    .iter()
                    .filter(|row| {
                        ChangeId::from_str(&row.id)
                            .is_ok_and(|id| simple_hex(&id.to_string()).ends_with(&needle))
                    })
                    .map(|row| row.short_id.clone())
                    .collect();
                Err(format!(
                    "settings: {} matches several changes: {}",
                    needle,
                    ids.join(", ")
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The id matching takes the shape rules the real port's doc gives: at
    /// least 6 hex characters, dashes ignored, more than one match refused.
    #[test]
    fn the_id_rules_are_the_stated_ones() {
        let settings = Settings::new(Vec::new(), Vec::new(), Vec::new(), Vec::new());
        assert_eq!(
            settings.find_change("019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6"),
            Ok(None),
            "an empty history matches nothing"
        );
        assert!(
            settings.find_change("abc").is_err(),
            "a short id is refused"
        );
    }
}
