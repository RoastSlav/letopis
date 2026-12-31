//! The `Models::complete` call of the router, in named steps: the request gates a
//! provider passes, the call itself, its answer, its failure, and the chain's
//! ending when nothing answered. The pieces [`Router::complete`] runs in order;
//! behaviour (texts, logs, order of writes, error values) is unchanged.

use std::sync::Arc;
use std::time::Instant;

use letopis_core::{
    error::ModelError,
    item::Sensitivity,
    model::{ModelRequest, ModelResponse, Role},
    pricing::CostSource,
};

use crate::provider::{Provider, ProviderError, ProviderKind};

use super::Router;

/// What one `complete` call carries across its chain loop: what was tried or
/// skipped, in order, and what the loop learned about why nothing answered.
#[derive(Default)]
pub(super) struct ChainRun {
    /// What was tried or skipped, in order, for the final error's detail.
    tried: Vec<String>,
    /// The providers that passed the request gates (sensitive, images, rerank),
    /// in order — the ones a back-off can wait for.
    eligible: Vec<String>,
    /// Whether the monthly budget skipped a cloud provider. Reaching
    /// the end of the loop means nothing answered, so a budget skip alone makes
    /// the call a budget refusal.
    budget_refused: bool,
    /// Whether any provider was down/out of quota (backed off) so the call may come back.
    any_backed_off: bool,
    /// Whether any provider failed but is not backed off (refused/bad response),
    /// so we don't know when the chain is back.
    any_failed_no_backoff: bool,
}

impl Router {
    /// One provider of the chain: its gates, then the call. `Some(response)`
    /// when the call answered and the chain is done; `None` when the provider
    /// was skipped or failed and the loop moves to the next name.
    pub(super) async fn attempt(
        &self,
        request: &ModelRequest,
        name: &str,
        run: &mut ChainRun,
    ) -> Option<ModelResponse> {
        let Some(provider) = self.provider(name) else {
            return None; // new() rejected unknown names; this is only defensive
        };
        if let Some(why) = gate_reason(request, provider.as_ref()) {
            self.skip_and_note(request, name, why, &mut run.tried).await;
            return None;
        }
        run.eligible.push(name.to_string());
        if self.wait_gates(request, provider, name, run).await {
            return None;
        }
        // The role's budget, only for a reasoning request.
        let budget = if request.reasoning {
            self.budgets.get(&request.role)
        } else {
            None
        };
        // Timing with Instant: the clock is for domain time, not for measuring.
        let started = Instant::now();
        match provider.complete(request, budget).await {
            Ok(response) => Some(
                self.answer(request, provider, name, response, started)
                    .await,
            ),
            Err(error) => {
                self.record_failure(request, provider, name, &error, started, run)
                    .await;
                None
            }
        }
    }

    /// An answered call: priced, recorded with the priced cost, its back-off
    /// lifted and noted on the monthly budget gate. The response comes back with
    /// the priced usage.
    pub(super) async fn answer(
        &self,
        request: &ModelRequest,
        provider: &Arc<dyn Provider>,
        name: &str,
        mut response: ModelResponse,
        started: Instant,
    ) -> ModelResponse {
        // Price the call: the recorded and returned cost is the
        // priced one, and its source travels with it.
        let priced = self.price(provider, &response.model, &response.usage).await;
        let mut usage = response.usage;
        usage.cost = priced.cost;
        let call = self
            .record(
                request,
                name,
                &response.model,
                true,
                None,
                Some(usage),
                Some(priced.source),
                millis_since(started),
            )
            .await;
        self.clear_back_off(name).await;
        // The monthly budget: note the answered call on the
        // gate, which keeps the running total and checks the soft
        // warning once a month.
        if let Some(gate) = &self.budget_gate {
            gate.note_call(&call).await;
        }
        response.usage = usage;
        response
    }

    /// A failed call: priced like an answered one when the provider reported
    /// usage (a cut-off — the tokens were spent and the money is known even
    /// though the answer never arrived), recorded with the attempt's cost
    /// source, noted on the monthly gate, and the back-off set — unless the
    /// budget was too small.
    pub(super) async fn record_failure(
        &self,
        request: &ModelRequest,
        provider: &Arc<dyn Provider>,
        name: &str,
        error: &ProviderError,
        started: Instant,
        run: &mut ChainRun,
    ) {
        // A timeout, a bad response or a 5xx means the request reached
        // the provider and may have used tokens: those attempts get a
        // cost source (unpriced for cloud, local for local providers).
        // Connection failures, 429 and other 4xx never got that far and
        // stay without one. A 5xx can only come from
        // the HTTP provider, which writes it as "HTTP <status>: …"; a
        // CLI's `Unreachable` detail is never a 5xx even if its stderr
        // happens to say so.
        let reached = match error {
            // A cut-off answer came back from the provider: tokens may
            // have been spent on it.
            ProviderError::Timeout
            | ProviderError::BadResponse(_)
            | ProviderError::CutOff { .. } => true,
            ProviderError::Unreachable(detail) => {
                provider.kind() != ProviderKind::Codex && detail.starts_with("HTTP 5")
            }
            ProviderError::OutOfQuota { .. } | ProviderError::Refused(_) => false,
        };
        // A cut-off reply carries the usage the provider reported: the
        // tokens were spent and the money is known even though the answer
        // never arrived. Price that usage like an answered
        // call — the reported cost first — and record it on the failed
        // attempt, so the month's budget total sees the spend. Every
        // other failed attempt carries no usage and gets the plain cost
        // source: unpriced for cloud, local for local providers. The
        // cut-off row also names the model that spent the money; every
        // other failed attempt keeps no model.
        let (usage, cost_source, recorded_model) = match error {
            ProviderError::CutOff { model, usage } => {
                let priced = self.price(provider, model, usage).await;
                let mut recorded = *usage;
                recorded.cost = priced.cost;
                (Some(recorded), Some(priced.source), model.clone())
            }
            _ => {
                let source = reached.then(|| {
                    if provider.is_local() {
                        CostSource::Local
                    } else {
                        CostSource::Unpriced
                    }
                });
                (None, source, String::new())
            }
        };
        let call = self
            .record(
                request,
                name,
                &recorded_model,
                false,
                Some(error.to_string()),
                usage,
                cost_source,
                millis_since(started),
            )
            .await;
        // The monthly budget: a call that reached the provider
        // but could not be priced is noted on the gate — only an answered
        // one counts towards the unmeasurable month; the
        // failed attempt still travels for the /status line.
        if let Some(gate) = &self.budget_gate {
            gate.note_call(&call).await;
        }
        // A reasoning timeout — or an answer cut off at the output limit,
        // where reasoning counts against the same limit —
        // means the budget was too small, not that the provider is down:
        // backing it off would block the plain fallback the caller tries
        // next.
        let budget_too_small = request.reasoning
            && matches!(error, ProviderError::Timeout | ProviderError::CutOff { .. });
        let outage = matches!(
            error,
            ProviderError::OutOfQuota { .. }
                | ProviderError::Unreachable(_)
                | ProviderError::Timeout
        );
        if outage {
            run.any_backed_off = true;
        } else {
            run.any_failed_no_backoff = true;
        }
        if !budget_too_small {
            self.set_back_off(name, error).await;
        }
        run.tried.push(format!("{name}: {error}"));
    }

    /// The gates a provider passes before its call goes out: a back-off wait,
    /// the monthly budget (a cloud provider while the gate refuses cloud calls,
    /// and — with the hard cap on — one that cannot be priced). `true` when the
    /// provider was skipped.
    pub(super) async fn wait_gates(
        &self,
        request: &ModelRequest,
        provider: &Arc<dyn Provider>,
        name: &str,
        run: &mut ChainRun,
    ) -> bool {
        // A backed-off provider waits.
        if let Some(until) = self.backed_off_until(name).await {
            run.any_backed_off = true;
            let why = format!("backed off until {}", self.hhmm(until));
            self.skip_and_note(request, name, &why, &mut run.tried)
                .await;
            return true;
        }
        // The monthly budget: a cloud provider is skipped while the
        // budget refuses cloud calls; a local provider is never refused.
        if !provider.is_local()
            && let Some(gate) = &self.budget_gate
            && let Some(refusal) = gate.cloud_verdict(request.role).await
        {
            let why = format!("budget: {}", refusal.as_str());
            self.skip_and_note(request, name, &why, &mut run.tried)
                .await;
            run.budget_refused = true;
            return true;
        }
        // The pre-call rule: with the hard cap on, a cloud
        // provider that cannot be priced is not called — a call nothing could
        // price makes the month unmeasurable, and then every cloud call is
        // refused. A cost-reporting provider (OpenRouter, a subscription CLI)
        // is always priced.
        if let Some(gate) = &self.budget_gate
            && gate.enforcing()
            && !provider.reports_cost()
            && !self.priceable(provider).await
        {
            self.skip_and_note(request, name, "budget: unpriceable", &mut run.tried)
                .await;
            run.budget_refused = true;
            return true;
        }
        false
    }

    /// The call's ending when nothing answered: a budget refusal, or unavailable
    /// with what was tried and when the chain may come back.
    pub(super) async fn chain_verdict(&self, run: &ChainRun) -> ModelError {
        // Whenever the budget skipped at least one cloud provider and
        // nothing answered, the call is refused with the typed error — a job
        // retries it later, a dream module stops with reason "budget". A mixed
        // budget+outage chain (cloud refused, the local model down) is
        // still a budget refusal — `Unavailable` would make the capture burn its
        // attempts on a chain that cannot answer. The tried list travels in the
        // detail for the log.
        if run.budget_refused {
            return ModelError::BudgetSpent {
                detail: format!(
                    "the monthly budget refused the cloud calls (tried: {})",
                    run.tried.join("; ")
                ),
            };
        }
        let retry_at = self.earliest_retry_at(&run.eligible).await;
        let backed_off = run.any_backed_off || retry_at.is_some();
        // A provider down with no back-off time means we don't know when it's back.
        let retry_at = if run.any_failed_no_backoff {
            None
        } else {
            retry_at
        };
        ModelError::Unavailable {
            tried: run.tried.clone(),
            retry_at,
            backed_off,
        }
    }
}

/// The request gates a provider must pass: a sensitive request reaches only a
/// provider the user trusts, an image request needs a provider that can
/// look, and a rerank request needs a provider that can rerank — the Codex CLI
/// cannot, so it is skipped for the rerank role like any other. `None` when the
/// provider may be used, `Some(why)` when it must be skipped.
fn gate_reason(request: &ModelRequest, provider: &dyn Provider) -> Option<&'static str> {
    if request.sensitivity == Sensitivity::Sensitive && !provider.trusted() {
        return Some("sensitive request, model not trusted");
    }
    if !request.images.is_empty() && !provider.supports_images() {
        return Some("no image support");
    }
    if request.role == Role::Rerank && !provider.supports_rerank() {
        return Some("no rerank support");
    }
    None
}

/// Milliseconds since `started`, capped at u32::MAX.
fn millis_since(started: Instant) -> u32 {
    u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX)
}
