//! The named steps of one answer ([`super::Bayun::answer_full`]), split out so the
//! answer step stays readable: the per-answer setup ([`prepare`]), the one
//! wider pass ([`widen`]), one tool call ([`run_tool`]), the answer's cleanup
//! ([`finish`]) and the conversation turns it stores ([`persist`]). The behaviour is
//! exactly what `answer_full` ran before the split: same texts, same order of writes,
//! same error values.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::tools::{AnswerState, ToolCtx, ToolImage, Tools};
use letopis_core::capture::Capture;
use letopis_core::chat::AnswerLine;
use letopis_core::ids::TurnId;
use letopis_core::turn::{Speaker, Turn};
use serde_json::Value;
use std::sync::Mutex;

use super::{about, context, images, reply};

/// Most tool calls one answer may make; after them the answer is forced.
const MAX_TOOL_CALLS: usize = 3;
/// What is added when the tool calls are used up: the forced message lists no tools.
const ANSWER_NOW: &str =
    "Answer now. No tools are available; reply only with the final JSON object.";
/// The wider pass's budget factor: when a reply says `found: false`, the
/// context is reassembled with this many times the token budget — the same collection
/// (which already includes one hop from the top hits), shown wider — and the model is
/// asked again, at most once. Only then may an answer say it doesn't know.
const WIDER_BUDGET_FACTOR: usize = 8;
/// What the model is told when the wider pass runs.
const WIDENED_NOTE: &str = "Your last reply said the knowledge shown lacked what the \
     question asks (found: false). The engine has looked wider: KNOWLEDGE may now hold \
     more items, including ones linked to what was shown before. Answer again from what \
     is shown; use the tools if you still need more.";

/// Everything one answer's tool loop carries: the context and the prompts as last
/// sent, the tool context, and the loop's bookkeeping (what was gathered since the
/// prompt, the budget, the repair, the wider pass, the final reply). [`prepare`] fills
/// it, the loop with [`widen`] and [`run_tool`] moves it, [`finish`] and [`persist`]
/// read it.
pub(super) struct AnswerRun {
    /// The context as last assembled; the wider pass replaces it.
    pub ctx: context::AnswerContext,
    /// What the tools can reach, with the URLs the model was shown (rule R12).
    pub tool_ctx: ToolCtx,
    /// The system and user prompts as last sent.
    pub system: String,
    /// The user prompt as last sent, with the tools listed.
    pub user: String,
    /// The user prompt with the TOOLS section emptied, for the forced answer.
    pub user_no_tools: String,
    /// The trace: what the answer was given and done with — the
    /// prompt as sent first (and the widened prompt, when a wider pass ran), then one entry per tool call, then whether the
    /// answer was forced. Cheap; `ask --show-context` prints it.
    pub trace: Vec<String>,
    /// Everything gathered since the prompt: tool results, the repair
    /// request, the forced line, the widened note.
    pub extras: Vec<String>,
    /// Tool calls made so far; at [`MAX_TOOL_CALLS`] the answer is forced.
    pub tool_calls: usize,
    /// Whether the answer was forced (the tool budget ran out).
    pub forced: bool,
    /// Whether the one repair attempt was already spent.
    pub repaired: bool,
    /// Whether the one wider pass ran.
    pub widened: bool,
    /// The numbers of the knowledge items the answer is about.
    pub about_numbers: Vec<usize>,
    /// The model's last raw reply, for the raw fallback.
    pub last_raw: String,
    /// The final reply once one stands: text, image numbers, found flag.
    pub final_reply: Option<(String, Vec<usize>, bool)>,
}

/// The per-answer setup: the context, the prompts as first sent, the tool context and
/// the trace's first entry (the prompt as sent). Every tool draws from the same fetch
/// budget, `fetch_links` included.
///
/// # Errors
///
/// [`EngineError::Store`] when a store read fails, [`EngineError::Invalid`] when the
/// prompt template has no system/user separator.
pub(super) async fn prepare(
    deps: &Deps,
    capture: &Capture,
    question: &str,
    tools: &Tools,
    context_tokens: usize,
) -> Result<AnswerRun, EngineError> {
    // The per-answer state: full budgets and the user's own words.
    let state = AnswerState::new(super::render::raw_message(capture));
    let ctx = context::assemble(deps, capture, question, tools, context_tokens).await?;
    let (system, user) = super::render(&ctx, &ctx.tools)?;
    let user_no_tools = super::render(&ctx, "")?.1;
    let trace = vec![user.clone()];
    // The URLs the model was shown (rule R12): `fetch_page` only fetches these, and
    // the answer keeps only these. The engine's one URL finder reads them.
    let allowed_urls = crate::links::find_urls(&user);

    let tool_ctx = ToolCtx {
        deps: deps.clone(),
        numbered_images: ctx
            .images
            .iter()
            .map(|img| ToolImage {
                sha256: img.sha256.clone(),
                sensitivity: img.sensitivity,
            })
            .collect(),
        allowed_urls: Mutex::new(allowed_urls),
        // The answer starts at the context's strictest; tools raise it.
        sensitivity: Mutex::new(ctx.sensitivity),
        shown: Mutex::new(Vec::new()),
        // The per-answer state: full budgets,
        // the user's own words, and the URLs this answer already tried.
        state,
        // The numbered knowledge items in the order shown: `expand`
        // reads the original message behind the item at position number - 1.
        numbered_items: Mutex::new(ctx.items.iter().map(|item| item.id).collect()),
        // The PAGES index in the order shown: `read_page` reads the page at
        // position number - 1 (rule R12: the model sees numbers, never ids).
        numbered_pages: ctx.pages.iter().map(|page| page.id).collect(),
        // The capture being answered: the prices `fetch_links`
        // stores are logged against it, like the price prefetch did.
        capture: Some(capture.id),
    };

    Ok(AnswerRun {
        ctx,
        tool_ctx,
        system,
        user,
        user_no_tools,
        trace,
        extras: Vec::new(),
        tool_calls: 0,
        forced: false,
        repaired: false,
        widened: false,
        about_numbers: Vec::new(),
        last_raw: String::new(),
        final_reply: None,
    })
}

/// The model says what it needs is not in what it was shown. One wider pass — the same
/// collection (which already includes one hop from the top hits) reassembled with a
/// wider budget, so more items are shown — then ask again, at most once. A `found: false`
/// reply that needs links can call `fetch_links` again here: URLs this answer already
/// tried are skipped, and the budget stays shared.
///
/// # Errors
///
/// [`EngineError::Store`] when the wider context read fails, [`EngineError::Invalid`]
/// when the prompt template has no system/user separator.
pub(super) async fn widen(
    deps: &Deps,
    capture: &Capture,
    question: &str,
    tools: &Tools,
    context_tokens: usize,
    run: &mut AnswerRun,
) -> Result<(), EngineError> {
    run.widened = true;
    let wide = context::assemble(
        deps,
        capture,
        question,
        tools,
        context_tokens.saturating_mul(WIDER_BUDGET_FACTOR),
    )
    .await?;
    // The sensitivity can only rise: the wider context shows
    // more of the collection.
    {
        let mut current = run
            .tool_ctx
            .sensitivity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *current = current.stricter(wide.sensitivity);
    }
    let (wide_system, wide_user) = super::render(&wide, &wide.tools)?;
    let wide_no_tools = super::render(&wide, "")?.1;
    // The URLs widen too (rule R12): the ones already shown stay
    // allowed; the new ones join.
    {
        let mut allowed = run
            .tool_ctx
            .allowed_urls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for url in crate::links::find_urls(&wide_user) {
            if !allowed.contains(&url) {
                allowed.push(url);
            }
        }
    }
    run.system = wide_system;
    run.user = wide_user;
    run.user_no_tools = wide_no_tools;
    // The trace carries the widened prompt too: what the
    // second pass was given, right after the first prompt.
    run.trace.push(run.user.clone());
    // The wider context renumbers the items and
    // the images the tools were shown; their records follow it, so
    // `expand` and `show_images` answer from the new numbering, not
    // the cut-down one the first pass ran with.
    {
        let mut items = run
            .tool_ctx
            .numbered_items
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *items = wide.items.iter().map(|item| item.id).collect();
    }
    run.tool_ctx.numbered_images = wide
        .images
        .iter()
        .map(|img| ToolImage {
            sha256: img.sha256.clone(),
            sensitivity: img.sensitivity,
        })
        .collect();
    run.tool_ctx.numbered_pages = wide.pages.iter().map(|page| page.id).collect();
    run.ctx = wide;
    run.extras.push(WIDENED_NOTE.to_string());
    Ok(())
}

/// What one tool reply leaves the loop to do: keep looping, or stop — the answer is
/// forced and the raw text stands.
#[derive(PartialEq, Eq)]
pub(super) enum ToolStep {
    /// Keep looping: the tool ran, or a repair attempt was queued.
    Continue,
    /// Stop: the raw text becomes the answer.
    Stop,
}

/// One tool call: an unknown tool gets the one repair attempt, like a bad reply; a
/// known one runs and its result joins the extras and the trace; at [`MAX_TOOL_CALLS`]
/// calls the answer is forced. A tool call after the answer was forced stops the loop:
/// the raw text becomes the answer, the same fallback as a second bad reply.
///
/// # Errors
///
/// Never: a tool's own failure is a message for the model (`error: …`), never an
/// engine error.
pub(super) async fn run_tool(
    tools: &Tools,
    run: &mut AnswerRun,
    text: &str,
    name: &str,
    args: &Value,
) -> ToolStep {
    if run.forced {
        // A tool call after the answer was forced: the raw text becomes
        // the answer, the same fallback as a second bad reply.
        return ToolStep::Stop;
    }
    let Some(tool) = tools.get(name) else {
        // An unknown tool: one repair attempt, like a bad reply.
        if run.repaired {
            return ToolStep::Stop;
        }
        run.repaired = true;
        run.extras.push(format!(
            "{text}\n\nYour reply was not valid: there is no tool \
             \"{name}\". Reply again with only the corrected JSON."
        ));
        return ToolStep::Continue;
    };
    let result = match tool.call(args, &run.tool_ctx).await {
        Ok(result) => result,
        Err(e) => format!("error: {e}"),
    };
    run.extras.push(format!("TOOL RESULT ({name}): {result}"));
    run.trace.push(format!(
        "tool {name} {args}\n{}",
        crate::text::cut(&result, 2000)
    ));
    run.tool_calls += 1;
    if run.tool_calls >= MAX_TOOL_CALLS {
        run.forced = true;
        run.extras.push(ANSWER_NOW.to_string());
    }
    ToolStep::Continue
}

/// The answer as it leaves the loop: the forced word closes the trace, the final reply
/// (or the raw fallback) is cleaned — stray citation markers stripped, capped, URLs not
/// shown removed (rules R13 and R12) — and the typed lines split out.
pub(super) fn finish(run: &mut AnswerRun) -> (String, Vec<AnswerLine>, Vec<String>) {
    // Whether the answer was forced (the tool budget ran out) is the
    // trace's last word.
    run.trace.push(format!("forced: {}", run.forced));

    let (text, show, _found) = match run.final_reply.take() {
        Some(triple) => triple,
        // Bad JSON twice (or a tool call after the forced answer): the raw text is
        // the answer, with any JSON fences stripped. A raw fallback carries no
        // `found` flag: it stands as it is, no wider pass.
        None => (reply::raw_answer(&run.last_raw), Vec::new(), true),
    };
    // Rule R13 caps and rule R12 keeps only shown URLs: the ones in the prompt,
    // plus the ones a `web_search` returned during this answer.
    let allowed: Vec<String> = run
        .tool_ctx
        .allowed_urls
        .lock()
        .map(|allowed| allowed.clone())
        .unwrap_or_default();
    // Stray citation markers like "[1]" never reach chat (the prompt forbids
    // them; this cleans any that slip through). They are stripped first: stripping
    // a marker also drops the space before it, so stripping after the filter would
    // join a shown URL to the text behind the marker (`…bank.example [1]@evil…` →
    // `…bank.example@evil…`) or build a URL out of a split scheme (`ht[1]tps://…`).
    let text = reply::strip_citation_markers(&text);
    // The cap runs before the filter: cutting can make a URL that was never shown
    // (a shown `https://bank.example.company.com` cut in the middle is
    // `https://bank.example.com`), so the filter runs last and removes the cut
    // fragment along with anything not shown. The few spaces the filter adds may
    // pass the cap by some characters; the channels split the answer at their own
    // limits (Discord 1900 per part, platform 2000; Telegram 4096 units), so the
    // extra spaces only add a part and never pass a platform limit. What follows
    // the filter only decorates whole lines (the tag split), which cannot join or
    // build a URL.
    let text = reply::cap_answer(&text);
    let text = reply::keep_shown_urls(&text, &allowed);
    // The answer's lines are typed — the model's `stored:` /
    // `estimate:` / `idea:` tags are parsed out of the filtered text. The clean
    // text is what the turn stores and every channel shows; the typed lines ride
    // along for the adapters that render estimates and ideas differently.
    let (text, lines) = reply::split_tagged(&text);
    let images = images::chosen_images(&run.ctx, &run.tool_ctx, show);
    (text, lines, images)
}

/// Stores the exchange as conversation turns — the user's raw message and Bayun's
/// answer — and records what the answer was about. The turn writes are the answer's
/// only writes; a failed write fails the answer.
///
/// # Errors
///
/// [`EngineError::Store`] when a turn write fails.
pub(super) async fn persist(
    deps: &Deps,
    run: &AnswerRun,
    capture: &Capture,
    text: &str,
) -> Result<(), EngineError> {
    // Bayun's reply is as sensitive as the answer was: what the tools pulled in, the
    // context it was built from, and the message itself.
    let answer_sensitivity = {
        let current = run
            .tool_ctx
            .sensitivity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        current.stricter(run.ctx.sensitivity)
    }
    .stricter(capture.input.sensitivity);
    let now = deps.clock.now();
    let channel = capture
        .input
        .channel
        .clone()
        .unwrap_or_else(|| "cli".to_string());
    // The user's raw message, not the quick pass's expanded question: the
    // rewrite must never become conversation history.
    deps.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: channel.clone(),
            speaker: Speaker::User,
            text: super::render::raw_message(capture),
            capture: Some(capture.id),
            sensitivity: capture.input.sensitivity,
            at: now,
        })
        .await?;
    let bayun_turn = Turn {
        id: TurnId::new(),
        channel,
        speaker: Speaker::Bayun,
        text: text.to_string(),
        capture: None,
        sensitivity: answer_sensitivity,
        at: now,
    };
    deps.store.add_turn(&bayun_turn).await?;
    // The answer records the items it was about (the model's `about`
    // numbers), so a later "what do you mean?" can be answered from the recent
    // conversation. Bookkeeping: a failed record is logged, never fatal.
    if !run.about_numbers.is_empty() {
        about::record_about(&run.ctx, deps, &bayun_turn.id, &run.about_numbers).await;
    }
    Ok(())
}
