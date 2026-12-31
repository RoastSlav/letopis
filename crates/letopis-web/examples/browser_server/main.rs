//! The browser test server: the real letopis-web router over a memory
//! store with the test credentials, the support's status and the harness's
//! switches and control routes. The browser tests drive it in a real
//! browser; nothing here ships in the app.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    reason = "a test server: it fails loudly on broken preconditions and prints its address"
)]

mod admin_seed;
mod fakechat;
mod seed;
mod stateful;

#[path = "../../tests/support/mod.rs"]
mod support;

use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::routing::get;
use letopis_core::ports::ChangeLogRead;

/// The harness switches, read from the environment once at start:
/// every one is a `LETOPIS_BROWSER_*` variable.
#[derive(Default)]
struct Switches {
    /// `LETOPIS_BROWSER_EMPTY`: the empty server.
    empty: bool,
    /// `LETOPIS_BROWSER_NOCHAT`: no chat routes.
    nochat: bool,
    /// `LETOPIS_BROWSER_FILING`: the filing capture and its `/__filing` run.
    filing: bool,
    /// `LETOPIS_BROWSER_MANY_DUE`: the extra due tasks.
    many_due: bool,
    /// `LETOPIS_BROWSER_LONGCHAT`: the long chat history.
    longchat: bool,
}

/// Whether an environment variable is set (any value counts, as in the harness).
fn on(name: &str) -> bool {
    std::env::var(name).is_ok()
}

impl Switches {
    /// Read the switches from the environment.
    fn from_env() -> Switches {
        Switches {
            empty: on("LETOPIS_BROWSER_EMPTY"),
            nochat: on("LETOPIS_BROWSER_NOCHAT"),
            filing: on("LETOPIS_BROWSER_FILING"),
            many_due: on("LETOPIS_BROWSER_MANY_DUE"),
            longchat: on("LETOPIS_BROWSER_LONGCHAT"),
        }
    }
}

/// The server's parts: the app, the ids the control routes hand back, the
/// filing run's id and the stateful admin port the router serves over.
struct Built {
    app: support::App,
    ids: seed::Ids,
    filing_run: String,
    stateful: Arc<stateful::Stateful>,
}

/// Build the app: the empty one when `LETOPIS_BROWSER_EMPTY` is set (
/// `support::empty_status()`, not the filled view), the seeded one otherwise.
/// The stateful port is built last, over the fake's canned answers, so its
/// starting state is what the seed put there.
async fn build(switches: &Switches) -> Built {
    let app = support::app().await;
    let mut ids = seed::Ids::default();
    let mut filing_run = String::new();
    if switches.empty {
        app.admin.set_status(Ok(support::empty_status()));
    } else {
        ids = seed::fill(&app, switches.many_due).await;
        admin_seed::fill(&app, &ids).await;
        let mut view = support::view();
        view.unprocessed = 12;
        // The canned view's recent runs carry ids the store never saw —
        // `support::view` fabricates them with `RunId::new()` — so the Home
        // page's "Last changes" links answered 404 on the run page. The
        // store's own recent runs stand in: every
        // link resolves. The seed stands first, so the store has runs to read.
        view.recent_runs = app
            .store
            .recent_runs(
                None,
                u32::try_from(view.recent_runs.len()).expect("two runs"),
            )
            .await
            .expect("recent runs");
        app.admin.set_status(Ok(view));
        if switches.filing {
            filing_run = seed::filing(&app).await;
        }
    }
    let stateful = Arc::new(stateful::Stateful::new(app.admin.clone(), app.clock.clone()).await);
    Built {
        app,
        ids,
        filing_run,
        stateful,
    }
}

/// The router: the app's, with the chat wired unless `LETOPIS_BROWSER_NOCHAT`
/// is set, and the harness's control routes in front of it. Both builds serve
/// over the stateful port: `support::app_with_chat` hard-wires
/// the fake's admin, so the chat's state is built here too.
async fn router(built: Built, switches: &Switches) -> Router {
    let Built {
        app,
        ids,
        filing_run,
        stateful,
    } = built;
    let control = control(&app, &ids, &filing_run, &stateful);
    let app = if switches.empty {
        // The harness's empty branch wires the chat unseeded, switch or no switch.
        fakechat::with_chat(&app, stateful, false, false).await
    } else if switches.nochat {
        plain(&app, stateful)
    } else {
        fakechat::with_chat(&app, stateful, true, switches.longchat).await
    };
    control.merge(app.router)
}

/// The router over the stateful port without the chat.
fn plain(app: &support::App, stateful: Arc<stateful::Stateful>) -> support::App {
    let deps = support::deps(app.store.clone(), app.clock.clone());
    let state = letopis_web::WebState::new(deps, app.service.clone(), stateful);
    let router = letopis_web::router(state.clone());
    support::App {
        router,
        state,
        store: app.store.clone(),
        clock: app.clock.clone(),
        service: app.service.clone(),
        admin: app.admin.clone(),
    }
}

/// The harness's control routes: `/__tick` advances the fake clock 30 s and
/// returns the current code, `/__pending/{n}` sets the pending settings count
/// (999 makes the read fail), `/__refuse/{action}` arms the next call of that
/// action to refuse with the canned words, `/__w1` returns the
/// run ids, `/__filing` the filing run. The pending count drives the stateful
/// port the pages read.
fn control(
    app: &support::App,
    ids: &seed::Ids,
    filing_run: &str,
    stateful: &Arc<stateful::Stateful>,
) -> Router {
    let clock = app.clock.clone();
    let pending_stateful = stateful.clone();
    let refuse_stateful = stateful.clone();
    let w1 = format!("{} {}", ids.first_run, ids.removed_id);
    let filing = filing_run.to_string();
    axum::Router::new()
        .route(
            "/__pending/{n}",
            get(move |Path(n): Path<usize>| {
                let stateful = pending_stateful.clone();
                async move {
                    stateful.set_pending(if n == 999 {
                        Err(letopis_core::ports::AdminError("down".into()))
                    } else {
                        Ok(n)
                    });
                    "set"
                }
            }),
        )
        .route(
            "/__refuse/{action}",
            get(move |Path(action): Path<String>| {
                let stateful = refuse_stateful.clone();
                async move {
                    stateful.arm_refusal(&action);
                    "armed"
                }
            }),
        )
        .route(
            "/__w1",
            get(move || {
                let w1 = w1.clone();
                async move { w1 }
            }),
        )
        .route(
            "/__filing",
            get(move || {
                let filing = filing.clone();
                async move { filing }
            }),
        )
        .route(
            "/__tick",
            get(move || {
                let clock = clock.clone();
                async move {
                    clock.advance(jiff::SignedDuration::from_secs(30));
                    support::code_now(&clock)
                }
            }),
        )
}

#[tokio::main]
async fn main() {
    let switches = Switches::from_env();
    let built = build(&switches).await;
    let router = router(built, &switches).await;
    let addr = std::env::var("LETOPIS_BROWSER_ADDR").unwrap_or_else(|_| "127.0.0.1:0".to_string());
    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    let local = listener.local_addr().expect("the local address");
    println!("listening on http://{local}");
    axum::serve(listener, router).await.expect("serve");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::{Method, StatusCode};
    use letopis_testkit::FakeClock;

    /// Log in through the router and hand back the session cookie.
    async fn cookie(router: &Router, clock: &FakeClock) -> String {
        let response = support::send(
            router,
            support::login_request(support::PASSWORD, &support::code_now(clock), "/"),
        )
        .await;
        support::session_cookie_value(&response).expect("the login set a cookie")
    }

    /// A request carrying the given cookie string.
    fn cookie_request(cookie: &str, method: Method, uri: &str) -> Request {
        Request::builder()
            .method(method)
            .uri(uri)
            .header(axum::http::header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap()
    }

    /// The `__Host-letopis_flash` cookie a redirect set, if it set one.
    fn flash_cookie(response: &axum::response::Response) -> Option<String> {
        let value = response
            .headers()
            .get(axum::http::header::SET_COOKIE)?
            .to_str()
            .ok()?;
        Some(value.split(';').next()?.trim().to_string())
    }

    /// Every file of the stateful module stays under the 500-line rule: before the split `stateful/mod.rs` held the tests and ran past
    /// it, so this guard fails without the split.
    #[test]
    fn every_stateful_file_stays_under_the_line_rule() {
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/examples/browser_server/stateful"
        );
        let mut files: Vec<String> = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(path) = stack.pop() {
            let entries = std::fs::read_dir(&path)
                .unwrap_or_else(|e| panic!("{} unreadable: {e}", path.display()));
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    files.push(path.display().to_string());
                }
            }
        }
        assert!(!files.is_empty(), "the stateful files were found");
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            let lines = text.lines().count();
            assert!(lines <= 500, "{file} runs to {lines} lines, over the rule");
        }
    }

    /// A settings write through the router stands on the reloaded page:
    /// the router serves over the stateful port, so the write changes
    /// what the section page reads.
    #[tokio::test]
    async fn a_setting_written_through_the_router_stands_on_the_page() {
        let switches = Switches::default();
        let built = build(&switches).await;
        let clock = built.app.clock.clone();
        let router = router(built, &switches).await;
        let token = cookie(&router, &clock).await;
        let page = support::body_text(
            support::send(
                &router,
                support::cookie_form(&token, Method::GET, "/settings/budget", ""),
            )
            .await,
        )
        .await;
        let csrf = support::csrf_of(&page).expect("the page carries the csrf token");
        let response = support::send(
            &router,
            support::cookie_form(
                &token,
                Method::POST,
                "/settings/set",
                &support::form_body(&[
                    ("csrf", &csrf),
                    ("path", "budget.monthly_usd"),
                    ("kind", "number"),
                    ("value", "4.5"),
                ]),
            ),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "the write redirects back to the section"
        );
        let page = support::body_text(
            support::send(
                &router,
                support::cookie_form(&token, Method::GET, "/settings/budget", ""),
            )
            .await,
        )
        .await;
        assert!(
            page.contains("value=\"4.5\""),
            "the saved value stands on the page"
        );
    }

    /// The `/__refuse/{action}` route: the armed write refuses with
    /// the canned words and the value stays as it was.
    #[tokio::test]
    async fn the_refuse_route_makes_the_next_write_refuse() {
        let switches = Switches::default();
        let built = build(&switches).await;
        let clock = built.app.clock.clone();
        let router = router(built, &switches).await;
        let token = cookie(&router, &clock).await;
        let response = support::send(
            &router,
            support::cookie_form(&token, Method::GET, "/__refuse/set_setting", ""),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the route arms the action"
        );
        let page = support::body_text(
            support::send(
                &router,
                support::cookie_form(&token, Method::GET, "/settings/budget", ""),
            )
            .await,
        )
        .await;
        let csrf = support::csrf_of(&page).expect("the page carries the csrf token");
        let response = support::send(
            &router,
            support::cookie_form(
                &token,
                Method::POST,
                "/settings/set",
                &support::form_body(&[
                    ("csrf", &csrf),
                    ("path", "budget.monthly_usd"),
                    ("kind", "number"),
                    ("value", "4.5"),
                ]),
            ),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "the refused write redirects back"
        );
        let mut cookie = format!("__Host-letopis_session={token}");
        if let Some(flash) = flash_cookie(&response) {
            cookie.push_str("; ");
            cookie.push_str(&flash);
        }
        let page = support::body_text(
            support::send(
                &router,
                cookie_request(&cookie, Method::GET, "/settings/budget"),
            )
            .await,
        )
        .await;
        assert!(
            page.contains("the hub refused the change"),
            "the refusal's words stand on the page"
        );
        assert!(page.contains("value=\"3\""), "the value did not change");
    }

    /// The server builds and answers: `/login` serves the login
    /// page and `/__tick` returns the current six-digit code.
    #[tokio::test]
    async fn the_server_serves_login_and_tick() {
        let switches = Switches::default();
        let router = router(build(&switches).await, &switches).await;
        let response = support::send(
            &router,
            Request::builder()
                .uri("/login")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = support::body_text(response).await;
        assert!(
            body.contains("password"),
            "the login page carries the password field"
        );
        let response = support::send(
            &router,
            Request::builder()
                .uri("/__tick")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        let code = support::body_text(response).await;
        assert_eq!(code.len(), 6, "the tick returns the six-digit code");
        assert!(
            code.chars().all(|c| c.is_ascii_digit()),
            "the code is digits"
        );
    }

    /// The empty server is really empty: the start page carries
    /// none of the filled status view's providers.
    #[tokio::test]
    async fn the_empty_server_shows_an_empty_status() {
        let switches = Switches {
            empty: true,
            ..Switches::default()
        };
        let built = build(&switches).await;
        let (token, _csrf) = support::login(&built.app).await;
        let response = support::send(
            &built.app.router,
            support::cookie_form(&token, Method::GET, "/", ""),
        )
        .await;
        let body = support::body_text(response).await;
        assert!(!body.contains("codex"), "the empty status has no providers");
        assert!(
            !body.contains("out of quota"),
            "the empty status has no provider details"
        );
    }
}
