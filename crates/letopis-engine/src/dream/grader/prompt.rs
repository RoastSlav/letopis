//! Filling the grader prompt (ARCHITECTURE.md §7): the numbered output lines and
//! the rendering of the whole file. Pure: no ports.

use super::TEMPLATE;
use crate::dream::grader::sample::Sampled;
use crate::error::EngineError;
use crate::prompt;

/// What the grader prompt carries, as plain parts: the output lines. The handler
/// fills these from the sampled outputs; a snapshot test can fill them directly.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GraderPrompt {
    /// One line per sampled output, numbers included.
    pub outputs: Vec<String>,
}

impl GraderPrompt {
    /// The values that fill the prompt template.
    pub fn prompt_values(&self) -> Vec<(&'static str, String)> {
        vec![("outputs", prompt::section(&self.outputs))]
    }
}

/// The system and user parts of the grader prompt, filled with the sampled outputs.
pub(super) fn render_prompt(sampled: &[Sampled]) -> Result<(String, String), EngineError> {
    let parts = GraderPrompt {
        outputs: sampled
            .iter()
            .map(|sampled| format!("[{}] {}", sampled.number, sampled.what))
            .collect(),
    };
    prompt::render_split(TEMPLATE, &parts.prompt_values(), "grader")
}

#[cfg(test)]
mod tests {
    use super::render_prompt;
    use crate::dream::grader::sample::Sampled;
    use crate::prompt;

    /// The snapshot runs the real prompt code — real [`Sampled`]s through
    /// [`render_prompt`] — so the numbered lines and the whole file are covered.
    #[test]
    fn the_prompt_snapshot() {
        let sampled = vec![
            Sampled {
                number: 1,
                what: "updated \"Car noise\" — it is a concrete step".to_string(),
            },
            Sampled {
                number: 2,
                what: "proposal (link): Link the 2023 service to new brakes".to_string(),
            },
        ];
        let (system, user) = render_prompt(&sampled).unwrap();
        insta::assert_snapshot!(format!("{system}\n---\n{user}"));
    }

    /// An empty list renders "(none)" — the caller never renders one (it skips
    /// the module when nothing is sampled), but the template stays well-formed.
    #[test]
    fn an_empty_list_renders_none() {
        assert_eq!(prompt::section(&[]), "(none)");
        let (system, user) = render_prompt(&[]).unwrap();
        assert!(system.contains("sample grader"), "{system}");
        assert!(user.contains("(none)"), "{user}");
    }
}
