//! The answers: [`Bayun`] implements the [`Answering`] port and
//! answers a question asked in a capture from what Letopis knows only. It assembles the
//! context, may call tools through the registry (ARCHITECTURE.md §8), cites what it
//! used, and stores the exchange as conversation turns. The reply is validated data with
//! one repair attempt (R13); the model refers to images only by their numbers and to
//! URLs only as it was shown them (R12).

mod about;
mod collect;
mod context;
mod images;
mod pages;
pub(crate) mod prices;
mod render;
mod reply;
mod steps;
mod upcoming;

pub use context::AnswerContext;
pub use images::ShownImage;
pub use pages::NumberedPage;
// The R12 URL filter, re-exported: the check step filters its question's links with it
// too, and it lives with the answer's reply helpers. The char-safe cut goes with it: the
// check question caps before filtering with the same cut.
pub use reply::{cut_to, keep_shown_urls};

use crate::answer_port::Answering;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::prompt;
use crate::tools::{PluginTool, Tools, WebSearchTool};
use async_trait::async_trait;
use letopis_core::capture::Capture;
use letopis_core::model::{ModelRequest, Role};
use letopis_core::ports::{PluginTools, WebSearch};
use reply::Reply;
use std::sync::Arc;

/// The answer prompt (ARCHITECTURE.md §7).
const TEMPLATE: &str = include_str!("../../prompts/answer.md");
/// The default answer context budget, in tokens, mirroring the config
/// default: the hub passes `[answer] context_tokens` through [`Bayun::with_tokens`].
pub const DEFAULT_CONTEXT_TOKENS: usize = 4096;

/// An answer with the images attached to it: the answering port
/// carries the images, so the reply can send them.
pub use crate::answer_port::Answer;

/// Answers questions from what Letopis knows (the [`Answering`] port), with a small tool
/// registry (ARCHITECTURE.md §8).
pub struct Bayun {
    deps: Deps,
    tools: Tools,
    /// The token budget the answer context fills items to.
    context_tokens: usize,
}

impl Bayun {
    /// A Bayun over `deps` with the standard tools and the default context budget.
    pub fn new(deps: Deps) -> Self {
        Self::with_tokens(deps, DEFAULT_CONTEXT_TOKENS)
    }

    /// A Bayun over `deps` with the standard tools and `context_tokens` as the answer
    /// context budget. The hub copies `[answer] context_tokens` here —
    /// the engine cannot depend on the config.
    pub fn with_tokens(deps: Deps, context_tokens: usize) -> Self {
        Self {
            deps,
            tools: Tools::standard(),
            context_tokens,
        }
    }

    /// Adds web search: the `web_search` tool joins the standard tools
    /// for the configured backend. The hub calls it when `[search]` is configured;
    /// without it the answer has no search and says so plainly.
    #[must_use]
    pub fn with_search(mut self, backend: Arc<dyn WebSearch>) -> Self {
        self.tools.register(Arc::new(WebSearchTool::new(backend)));
        self
    }

    /// The tools' prompt lines, one per tool (what the model is told it can call).
    #[must_use]
    pub fn tool_lines(&self) -> String {
        self.tools.describe_all()
    }

    /// Adds one tool per tool the plugins declare (`<plugin>_<tool>`), read now: plugins
    /// started later appear after the next restart. A name that exists is kept as it is.
    #[must_use]
    pub fn with_plugin_tools(mut self, port: Arc<dyn PluginTools>) -> Self {
        for info in port.list() {
            self.tools
                .register_new(Arc::new(PluginTool::new(info, port.clone())));
        }
        self
    }

    /// Answers `question`, which was asked in `capture`: assembles the context, runs the
    /// tool loop (at most 3 tool calls, then the answer is forced), validates the reply
    /// (one repair attempt, then the raw text is the answer), stores the question and
    /// the answer as conversation turns, and returns the answer with the images to
    /// attach. The steps live in [`steps`](self::steps) — setup ([`steps::prepare`]),
    /// the one wider pass ([`steps::widen`]), one tool call ([`steps::run_tool`]), the
    /// cleanup ([`steps::finish`]) and the stored turns ([`steps::persist`]).
    ///
    /// # Errors
    ///
    /// [`EngineError::Model`] when a model call fails, [`EngineError::Store`] when a
    /// store read or write fails, [`EngineError::Invalid`] when the prompt template has
    /// no system/user separator.
    pub async fn answer_full(
        &self,
        capture: &Capture,
        question: &str,
    ) -> Result<Answer, EngineError> {
        let mut run = steps::prepare(
            &self.deps,
            capture,
            question,
            &self.tools,
            self.context_tokens,
        )
        .await?;

        while run.final_reply.is_none() {
            let base = if run.forced {
                &run.user_no_tools
            } else {
                &run.user
            };
            // The sensitivity as the tools have raised it: every request, the
            // forced one included, goes at the strictest thing gathered so far. The lock
            // is released before the call; a poisoned lock keeps the value it held.
            let sensitivity = {
                let current = run
                    .tool_ctx
                    .sensitivity
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *current
            };
            let request = ModelRequest {
                role: Role::Chat,
                system: run.system.clone(),
                user: message(base, &run.extras),
                images: Vec::new(),
                json: true,
                reasoning: false,
                sensitivity,
            };
            let text = self.deps.models.complete(request).await?.text;
            run.last_raw = text.clone();
            match reply::parse_reply(&text) {
                Ok(Reply::Answer {
                    text,
                    show,
                    found,
                    about,
                }) => {
                    if !found && !run.widened {
                        steps::widen(
                            &self.deps,
                            capture,
                            question,
                            &self.tools,
                            self.context_tokens,
                            &mut run,
                        )
                        .await?;
                        continue;
                    }
                    run.final_reply = Some((text, show, found));
                    run.about_numbers = about;
                }
                Ok(Reply::Tool { name, args }) => {
                    let step = steps::run_tool(&self.tools, &mut run, &text, &name, &args).await;
                    if step == steps::ToolStep::Stop {
                        break;
                    }
                }
                Err(e) => {
                    if run.repaired {
                        break;
                    }
                    run.repaired = true;
                    run.extras.push(format!(
                        "{text}\n\nYour reply was not valid: {e}. Reply again with only the \
                         corrected JSON."
                    ));
                }
            }
        }

        let (text, lines, images) = steps::finish(&mut run);
        steps::persist(&self.deps, &run, capture, &text).await?;
        Ok(Answer {
            text,
            images,
            lines,
            trace: run.trace,
        })
    }
}

#[async_trait]
impl Answering for Bayun {
    async fn answer(&self, capture: &Capture, question: &str) -> Result<Answer, EngineError> {
        self.answer_full(capture, question).await
    }
}

/// The system and user parts of the answer prompt, with `tools` filling the TOOLS
/// section (empty means "(none)", for the forced answer, which lists no tools).
fn render(ctx: &AnswerContext, tools: &str) -> Result<(String, String), EngineError> {
    let mut owned: Vec<(&str, String)> = ctx.prompt_values();
    for (name, value) in owned.iter_mut() {
        if *name == "tools" {
            *value = if tools.is_empty() {
                "(none)".to_string()
            } else {
                tools.to_string()
            };
        }
    }
    prompt::render_split(TEMPLATE, &owned, "answer")
}

/// The message to send: the base prompt plus everything gathered since (tool results,
/// the repair request, the forced line).
fn message(base: &str, extras: &[String]) -> String {
    let mut out = base.to_string();
    for extra in extras {
        out.push_str("\n\n");
        out.push_str(extra);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{AnswerContext, render};
    use letopis_core::item::Sensitivity;

    fn dummy_context() -> AnswerContext {
        AnswerContext {
            now_local: "Wednesday 2026-12-09 10:00 (Europe/Sofia)".to_string(),
            arrival: "a message on Discord".to_string(),
            question: "test?".to_string(),
            expansion: None,
            recent: Vec::new(),
            items: Vec::new(),
            page_blocks: Vec::new(),
            pages: Vec::new(),
            images: Vec::new(),
            preferences: Vec::new(),
            tools: "(none)".to_string(),
            sensitivity: Sensitivity::Normal,
            filed_this_message: true,
            last_import: None,
        }
    }

    /// The prompt asks the model to answer every question in a multi-question message.
    #[test]
    fn the_prompt_asks_to_answer_every_question() {
        let (system, _user) = render(&dummy_context(), "").unwrap();
        assert!(
            system.contains("answer every one of them, in the same"),
            "{system}"
        );
    }

    /// When nothing was filed for this message, the reply prompt must say so and must
    /// forbid claiming it was noted/saved/recorded.
    #[test]
    fn the_prompt_knows_when_nothing_was_filed() {
        let mut ctx = dummy_context();
        ctx.filed_this_message = false;
        let (system, user) = render(&ctx, "").unwrap();
        assert!(
            system.contains("must not say or imply that you noted, saved, recorded"),
            "{system}"
        );
        assert!(
            user.contains("FILED THIS MESSAGE: no — nothing from this message was filed"),
            "{user}"
        );

        ctx.filed_this_message = true;
        let (_system, user) = render(&ctx, "").unwrap();
        assert!(
            user.contains("FILED THIS MESSAGE: yes — this message was filed"),
            "{user}"
        );
    }

    /// The prompt forbids made-up limits and requires tools before giving up.
    #[test]
    fn the_prompt_forbids_made_up_limits() {
        let (system, _user) = render(&dummy_context(), "").unwrap();
        assert!(
            system.contains("Never say you can't check, look up or verify something"),
            "{system}"
        );
        assert!(system.contains("actually failed"), "{system}");
        assert!(
            system.contains("call `look_up` (or another search or"),
            "{system}"
        );
        assert!(
            system.contains("computed with the `calculate` tool"),
            "{system}"
        );
    }

    /// The prompt tells the model to use changed:true for "what changed" questions.
    #[test]
    fn the_prompt_asks_for_changed_window() {
        let (system, _user) = render(&dummy_context(), "").unwrap();
        assert!(system.contains("`changed: true`"), "{system}");
        assert!(system.contains("query is optional and ignored"), "{system}");
    }
}
