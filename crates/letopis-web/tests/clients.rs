//! The API clients pages tests: the list over the canned
//! [`FakeAdmin`] — one row per live client (the name linking to its page, the
//! "Sees sensitive items" tag, the scopes as their words under "May", the
//! last call or "not used yet") with no form and no button in any row, the
//! heading row with the intro and the "Add client" link, the revoked ones in
//! a closed `<details>`, the escaping of hostile names and scopes — plus the
//! client's page `/clients/c/{name}` holding every action, the unknown and
//! revoked names as the 404, a client named `revoke` standing on its own page,
//! and the add form on `/clients/new` with its CSRF token.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::Method;
use letopis_core::admin::ClientView;
use letopis_core::api_client::Scope;
use letopis_testkit::fixtures;
use support::{App, app, body_text, cookie_form, login, send};

/// One canned client view: the scope texts parsed, the times via `fixtures::ts`.
fn view(
    name: &str,
    trusted: bool,
    scopes: &[&str],
    created: &str,
    revoked: Option<&str>,
    last: Option<&str>,
) -> ClientView {
    ClientView {
        name: name.to_string(),
        trusted,
        scopes: scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect(),
        created_at: fixtures::ts(created),
        revoked_at: revoked.map(fixtures::ts),
        last_call: last.map(fixtures::ts),
    }
}

/// The canned clients: a live trusted one, a live untrusted one with a plugin
/// scope and a held `plugin:gone` the plugin list does not name (its box must stand and be checked, or Save drops it silently),
/// a live one named `revoke` (a valid client name: the page lives
/// under `/clients/c/`), and a revoked one. The fake hands them out as set —
/// the port (the hub) is what sorts newest first.
fn canned() -> Vec<ClientView> {
    vec![
        view(
            "hermes",
            true,
            &["read", "write"],
            "2026-12-07T10:00:00Z",
            None,
            Some("2026-12-08T09:00:00Z"),
        ),
        view(
            "collector",
            false,
            &["collect", "plugin:finance", "plugin:gone"],
            "2026-12-07T11:00:00Z",
            None,
            None,
        ),
        view(
            "revoke",
            false,
            &["read"],
            "2026-12-07T12:00:00Z",
            None,
            None,
        ),
        view(
            "old",
            false,
            &["read"],
            "2026-12-05T10:00:00Z",
            Some("2026-12-06T08:30:00Z"),
            Some("2026-12-05T12:00:00Z"),
        ),
    ]
}

/// The page for the canned clients, as the logged-in owner sees it.
async fn page() -> String {
    let app = app().await;
    app.admin.set_clients(Ok(canned()));
    let (token, _csrf) = login(&app).await;
    body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/clients", ""),
        )
        .await,
    )
    .await
}

/// 1. Every live client shows its name, the trust tag when trusted, the scopes
///    as their words and the last call. Sofia in December is UTC+2, so the
///    times read an hour and a half later.
#[tokio::test]
async fn lists_clients_with_scopes_trust_dates_and_last_call() {
    let page = page().await;
    assert!(page.contains(">hermes</a>"), "{page}");
    assert!(page.contains(">collector</a>"), "{page}");
    assert!(page.contains(">revoke</a>"), "{page}");
    assert!(page.contains("Sees sensitive items"), "{page}");
    assert!(
        page.contains("<time datetime=\"2026-12-08T11:00\">today 11:00</time>"),
        "{page}"
    );
    // The collector never called.
    assert!(page.contains("not used yet"), "{page}");
}

/// 2. The revoked clients sit in a closed `<details>` "1 revoked" with their
///    revocation date; a live row carries no revocation cell and no dash
///    anywhere.
#[tokio::test]
async fn a_revoked_client_shows_its_revocation_date() {
    let page = page().await;
    assert!(page.contains("<details class=\"revoked\">"), "{page}");
    assert!(page.contains("<summary>1 revoked</summary>"), "{page}");
    let revoked = "<time datetime=\"2026-12-06T10:30\">2026-12-06 10:30</time>";
    assert!(page.contains(revoked), "{page}");
    assert_eq!(page.matches(revoked).count(), 1, "{page}");
    assert!(!page.contains("—"), "{page}");
    // The drawer is closed: no `open` attribute on it.
    assert!(!page.contains("<details class=\"revoked\" open"), "{page}");
}

/// 3. Hostile names and scopes are escaped: the raw markup never appears, only
///    its escaped text — in the name link's label and the scope's word. A
///    plugin scope is built directly — its text is not a valid scope text for
///    a link, which is the point.
#[tokio::test]
async fn names_and_scopes_are_escaped() {
    let app = app().await;
    let hostile = ClientView {
        name: "<script>alert(1)</script>".into(),
        trusted: false,
        scopes: [
            Scope::Plugin("<b>x</b>".into()),
            "read".parse::<Scope>().unwrap(),
        ]
        .into_iter()
        .collect(),
        created_at: fixtures::ts("2026-12-07T10:00:00Z"),
        revoked_at: None,
        last_call: None,
    };
    app.admin.set_clients(Ok(vec![hostile]));
    let (token, _csrf) = login(&app).await;
    let page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/clients", ""),
        )
        .await,
    )
    .await;
    assert!(!page.contains("<script>alert(1)</script>"), "{page}");
    assert!(
        page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{page}"
    );
    // The word carries the hostile plugin name, escaped; the raw form never.
    // (the list's cell has only its first letter a
    // capital, so the word reads lowercase here.)
    assert!(
        page.contains("use the &lt;b&gt;x&lt;/b&gt; plugin"),
        "{page}"
    );
    assert!(!page.contains("plugin:<b>x</b>"), "{page}");
}

/// 4. With no clients the page says so and shows no table.
#[tokio::test]
async fn no_clients_says_so() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/clients", ""),
        )
        .await,
    )
    .await;
    assert!(page.contains("No API clients yet."), "{page}");
    assert!(!page.contains("<table"), "{page}");
}

/// 5. The nav carries the Clients entry, active on the page, the breadcrumb
///    reads "Settings / Clients" and the title is fixed to "API clients".
#[tokio::test]
async fn the_nav_entry_and_fixed_title() {
    let page = page().await;
    assert!(
        page.contains("<title>API clients · Letopis</title>"),
        "{page}"
    );
    assert!(
        page.contains("href=\"/clients\" aria-current=\"page\""),
        "{page}"
    );
    assert!(page.contains(">Clients</a>"), "{page}");
    assert!(
        page.contains("<p class=\"where\"><a href=\"/settings\">Settings</a> / Clients</p>"),
        "{page}"
    );
}

/// 6. The page body carries no token: no `lt_` value ever reaches it — the
///    token exists only on the add's one-time page.
#[tokio::test]
async fn the_page_carries_no_token() {
    let page = page().await;
    let main = page
        .split_once("<main ")
        .map(|(_, rest)| rest.split_once("</main>").map_or(rest, |(main, _)| main))
        .unwrap_or(page.as_str());
    assert!(!main.contains("lt_"), "{main}");
}

/// 7. a row has no forms at all — every `<tr>` of the list, live and
///    revoked, holds no `<form`; the row's actions are the small links alone.
#[tokio::test]
async fn a_row_has_no_forms() {
    let page = page().await;
    let rows: Vec<&str> = page.split("<tr role=\"row\">").skip(1).collect();
    assert!(!rows.is_empty(), "{page}");
    for row in rows {
        let row = row.split_once("</tr>").map_or(row, |(row, _)| row);
        assert!(!row.contains("<form"), "{row}");
    }
}

/// The item-1 setup as one fetch of the list: plugins `finance` and `notes`;
/// the canned clients. Returns the app, the session cookie and the page.
async fn list_setup() -> (App, String, String) {
    let app = app().await;
    app.admin
        .set_plugin_names(Ok(vec!["finance".to_string(), "notes".to_string()]));
    app.admin.set_clients(Ok(canned()));
    let (token, _csrf) = login(&app).await;
    let page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/clients", ""),
        )
        .await,
    )
    .await;
    (app, token, page)
}

/// 8. the scopes read as their words in the list's
///    "May" cell — only the cell's first letter a capital, in the order of
///    `order_key` — and the raw scope texts stand in no cell of the list.
#[tokio::test]
async fn scopes_read_in_words() {
    let (_app, _token, page) = list_setup().await;
    assert!(
        page.contains(
            "<td role=\"cell\" data-label=\"May\" class=\"list-text\">Read, add and change</td>"
        ),
        "{page}"
    );
    assert!(
        page.contains(
            "<td role=\"cell\" data-label=\"May\" class=\"list-text\">Send computer history, use the finance plugin, use the gone plugin</td>"
        ),
        "{page}"
    );
}

/// Every `<form ...>...</form>` block of a page, in order.
fn forms_of(page: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = page;
    while let Some((_before, after)) = rest.split_once("<form") {
        match after.split_once("</form>") {
            Some((body, rest_after)) => {
                out.push(format!("<form{body}</form>"));
                rest = rest_after;
            }
            None => break,
        }
    }
    out
}

/// The client's page `/clients/c/{name}` as the logged-in owner sees it.
async fn client_page(app: &App, token: &str, name: &str) -> String {
    body_text(
        send(
            &app.router,
            cookie_form(token, Method::GET, &format!("/clients/c/{name}"), ""),
        )
        .await,
    )
    .await
}

/// 9. the client's page holds every action — the scopes form with its
///    checkboxes and "Save scopes", the trust sentence with "Trust…" (the
///    untrusted) or the stop form (the trusted), and the danger "Revoke…" —
///    each posting or linking to its own route with the name from the record.
#[tokio::test]
async fn the_client_page_holds_every_action() {
    let (app, token, _page) = list_setup().await;
    let collector = client_page(&app, &token, "collector").await;
    assert!(collector.contains("<h1>collector</h1>"), "{collector}");
    // "Added …" on the client's page — the creation
    // date, rendered by the clock's zone (Sofia, UTC+2 in December: 13:00
    // local, yesterday against the fake clock's 2026-12-08).
    assert!(
        collector.contains("Added <time datetime=\"2026-12-07T13:00\">yesterday 13:00</time>"),
        "{collector}"
    );
    assert!(
        collector.contains("Never gets sensitive items."),
        "{collector}"
    );
    // The scopes form: the hidden name and the CSRF, the boxes, Save.
    let scopes = forms_of(&collector)
        .into_iter()
        .find(|form| form.contains("action=\"/clients/scopes\""))
        .unwrap_or_else(|| panic!("no scopes form: {collector}"));
    assert!(
        scopes.contains("name=\"name\" value=\"collector\""),
        "{scopes}"
    );
    assert!(scopes.contains(">Save</button>"), "{scopes}");
    assert!(collector.contains("<h2>What it may do</h2>"), "{collector}");
    assert!(
        collector.contains("<h2>Sensitive items</h2>"),
        "{collector}"
    );
    assert!(collector.contains("<h2>Revoke</h2>"), "{collector}");
    // d: the sentence stands before the Revoke… button.
    assert!(
        collector.contains("Its token stops working at once."),
        "{collector}"
    );
    // The trust and revoke links of the untrusted client.
    assert!(
        collector.contains(
            "<a class=\"btn btn-secondary\" href=\"/clients/trust?name=collector\">Trust…</a>"
        ),
        "{collector}"
    );
    assert!(
        collector.contains(
            "<a class=\"btn btn-danger\" href=\"/clients/revoke?name=collector\">Revoke…</a>"
        ),
        "{collector}"
    );
    // The trusted client: the sentence, the stop form, the revoke — no Trust…
    let hermes = client_page(&app, &token, "hermes").await;
    assert!(hermes.contains("May see sensitive items."), "{hermes}");
    let untrust = forms_of(&hermes)
        .into_iter()
        .find(|form| form.contains("action=\"/clients/untrust\""))
        .unwrap_or_else(|| panic!("no untrust form: {hermes}"));
    assert!(
        untrust.contains("name=\"name\" value=\"hermes\""),
        "{untrust}"
    );
    assert!(untrust.contains(">Stop trusting</button>"), "{untrust}");
    assert!(
        hermes.contains(
            "<a class=\"btn btn-danger\" href=\"/clients/revoke?name=hermes\">Revoke…</a>"
        ),
        "{hermes}"
    );
    assert!(
        !hermes.contains("href=\"/clients/trust?name=hermes\""),
        "{hermes}"
    );
    // The facts: added and last call.
    assert!(
        hermes.contains("Last call <time datetime=\"2026-12-08T11:00\">today 11:00</time>"),
        "{hermes}"
    );
    assert!(collector.contains("not used yet"), "{collector}");
}

/// 10. an unknown or a revoked name is the plain 404 — the page's own
///    content never names it (the frame's hidden return field carries the
///    address, as it does on every page) — and an over-long name is the 404 too.
#[tokio::test]
async fn an_unknown_or_revoked_name_is_not_found() {
    let (app, token, _page) = list_setup().await;
    let long = "a".repeat(41);
    for name in ["ghost", "old", long.as_str()] {
        let response = send(
            &app.router,
            cookie_form(&token, Method::GET, &format!("/clients/c/{name}"), ""),
        )
        .await;
        assert_eq!(
            response.status(),
            axum::http::StatusCode::NOT_FOUND,
            "{name}"
        );
        let body = body_text(response).await;
        let main = body
            .split_once("<main ")
            .map(|(_, rest)| rest.split_once("</main>").map_or(rest, |(main, _)| main))
            .unwrap_or(body.as_str());
        assert!(!main.contains(&long), "{name}");
        assert!(!main.contains("ghost"), "{name}");
        assert!(!main.contains(">old<"), "{name}");
    }
}

/// 11. `new`, `add`, `revoke`, `trust`, `untrust` and `scopes` are
///    valid client names — a client named `revoke` stands on its own page, and
///    the action's address stays the action's.
#[tokio::test]
async fn a_client_named_revoke_stands_on_its_own_page() {
    let (app, token, _page) = list_setup().await;
    let page = client_page(&app, &token, "revoke").await;
    assert!(page.contains("<h1>revoke</h1>"), "{page}");
    let scopes = forms_of(&page)
        .into_iter()
        .find(|form| form.contains("action=\"/clients/scopes\""))
        .unwrap_or_else(|| panic!("no scopes form: {page}"));
    assert!(
        scopes.contains("name=\"name\" value=\"revoke\""),
        "{scopes}"
    );
    // The revoke question page stays the action's own, for this client too.
    let question = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/clients/revoke?name=revoke", ""),
        )
        .await,
    )
    .await;
    assert!(question.contains("<h1>Revoke revoke?</h1>"), "{question}");
}

/// 12. The scope checkboxes come from the basic scopes, the plugin list and
///     the scopes the client holds, in the order of `labels::order_key` — the
///     enum's own order for the four basic scopes, then the plugins by their
///     names (c). The label is the scope's capitalised
///     word, the held ones checked — and the held `plugin:gone` the plugin
///     list does not name stands and is checked too, so Save
///     never drops it silently.
#[tokio::test]
async fn the_scope_checkboxes_come_from_basic_plus_the_plugin_list_plus_held() {
    let (app, token, _page) = list_setup().await;
    let collector = client_page(&app, &token, "collector").await;
    let form = forms_of(&collector)
        .into_iter()
        .find(|form| form.contains("action=\"/clients/scopes\""))
        .unwrap_or_else(|| panic!("no scopes form: {collector}"));
    let boxes = scope_checkboxes(&form);
    let values: Vec<&str> = boxes.iter().map(|(value, _)| value.as_str()).collect();
    assert_eq!(
        values,
        [
            "read",
            "write",
            "collect",
            "voice",
            "plugin:finance",
            "plugin:gone",
            "plugin:notes"
        ],
        "{form}"
    );
    let held: Vec<&str> = boxes
        .iter()
        .filter(|(_, checked)| *checked)
        .map(|(value, _)| value.as_str())
        .collect();
    assert_eq!(held, ["collect", "plugin:finance", "plugin:gone"], "{form}");
    // The label is the scope's word, capitalised.
    assert!(form.contains(">Send computer history</label>"), "{form}");
    assert!(form.contains(">Use the finance plugin</label>"), "{form}");
    assert!(form.contains(">Use the gone plugin</label>"), "{form}");
    assert!(form.contains(">Read</label>"), "{form}");
    // The trusted client's form: only its own two scopes are checked.
    let hermes = client_page(&app, &token, "hermes").await;
    let hermes_form = forms_of(&hermes)
        .into_iter()
        .find(|form| form.contains("action=\"/clients/scopes\""))
        .unwrap_or_else(|| panic!("no scopes form for hermes: {hermes}"));
    let hermes_boxes = scope_checkboxes(&hermes_form);
    assert_eq!(
        hermes_boxes
            .iter()
            .filter(|(_, checked)| *checked)
            .map(|(value, _)| value.as_str())
            .collect::<Vec<_>>(),
        ["read", "write"],
        "{hermes_form}"
    );
}

/// Every scope checkbox of a form as `(value, checked)`, in order.
fn scope_checkboxes(form: &str) -> Vec<(String, bool)> {
    form.split("<input")
        .filter(|part| part.contains("name=\"scope\""))
        .filter_map(|part| {
            let value = part
                .split_once("value=\"")?
                .1
                .split_once('"')?
                .0
                .to_string();
            Some((value, part.contains("checked")))
        })
        .collect()
}

/// 13. the add form lives on its own page `/clients/new` — it
///     pre-checks the default scopes (read and write), not the rest, carries
///     the name field, the single "May see sensitive items" tick box with its
///     sentence (the second tick box is gone) and the "Add client" button,
///     with the session's CSRF token.
#[tokio::test]
async fn the_add_form_prechecks_the_default_scopes() {
    let (app, token, list_page) = list_setup().await;
    let page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/clients/new", ""),
        )
        .await,
    )
    .await;
    let add = forms_of(&page)
        .into_iter()
        .find(|form| form.contains("action=\"/clients/add\""))
        .unwrap_or_else(|| panic!("no add form: {page}"));
    assert!(add.contains("maxlength=\"40\""), "{add}");
    assert!(add.contains("name=\"trusted\""), "{add}");
    // The second tick box is gone: the question page stands in.
    assert!(!add.contains("name=\"confirm\""), "{add}");
    assert!(add.contains("May see sensitive items"), "{add}");
    // e: the sentence stands directly under its tick box
    // as a hint in the same group.
    assert!(add.contains("<legend>What it may do</legend>"), "{add}");
    // the hint stands as the line's next child, directly
    // under the words — it follows the label's close, and the box points at it.
    assert!(add.contains("aria-describedby=\"trusted-hint\""), "{add}");
    assert!(
        add.contains("</label><small class=\"hint\" id=\"trusted-hint\">Once trusted, this client may then be shown sensitive personal data.</small>"),
        "{add}"
    );
    let boxes = scope_checkboxes(&add);
    for (value, checked) in [
        ("read", true),
        ("write", true),
        ("collect", false),
        ("voice", false),
        ("plugin:finance", false),
        ("plugin:notes", false),
    ] {
        assert!(
            boxes.contains(&(value.to_string(), checked)),
            "{add}: {boxes:?}"
        );
    }
    // A scope no client holds and the plugin list does not name is not offered.
    assert!(
        !boxes.iter().any(|(value, _)| value == "plugin:gone"),
        "{add}"
    );
    assert!(add.contains(">Add client</button>"), "{add}");
    // The list holds no add form at all any more.
    assert!(
        !list_page.contains("action=\"/clients/add\""),
        "{list_page}"
    );
}

/// 14. the revoked client stands in the drawer with its name and no
///    action of any kind — no link to its page, which is the 404; the live
///    rows carry their links.
#[tokio::test]
async fn a_revoked_client_has_no_actions() {
    let (_app, _token, page) = list_setup().await;
    let drawer = page
        .split_once("<details class=\"revoked\">")
        .map(|(_, rest)| rest.split_once("</details>").map_or(rest, |(d, _)| d))
        .unwrap_or_default();
    assert!(drawer.contains(">old</td>"), "{drawer}");
    assert!(!drawer.contains("<a"), "{drawer}");
    assert!(!page.contains("href=\"/clients/c/old\""), "{page}");
    assert!(page.contains("href=\"/clients/c/hermes\""), "{page}");
    assert!(page.contains("href=\"/clients/c/collector\""), "{page}");
}

/// 15. the rows hold no buttons at all — no `<a class=
///     "btn` in any row — and the trust and revoke actions stand on the
///     client's page alone.
#[tokio::test]
async fn the_rows_hold_no_buttons() {
    let (app, token, page) = list_setup().await;
    let rows: Vec<&str> = page.split("<tr role=\"row\">").skip(1).collect();
    assert!(!rows.is_empty(), "{page}");
    for row in rows {
        let row = row.split_once("</tr>").map_or(row, |(row, _)| row);
        assert!(!row.contains("<a class=\"btn"), "{row}");
    }
    // The actions stand on the client's page, for both states.
    let collector = client_page(&app, &token, "collector").await;
    assert!(
        collector.contains("href=\"/clients/trust?name=collector\""),
        "{collector}"
    );
    assert!(
        collector.contains("href=\"/clients/revoke?name=collector\""),
        "{collector}"
    );
    let hermes = client_page(&app, &token, "hermes").await;
    assert!(
        hermes.contains("href=\"/clients/revoke?name=hermes\""),
        "{hermes}"
    );
}

/// 16. the heading row — the heading, then the real
///     "Add client" button (`btn btn-secondary`), then the intro paragraph,
///     in that order in the html; the grid areas place them.
#[tokio::test]
async fn the_heading_carries_the_intro_and_the_add_link() {
    let (_app, _token, page) = list_setup().await;
    assert!(
        page.contains(
            "Apps and computers that may use Letopis. A trusted one also sees sensitive items."
        ),
        "{page}"
    );
    let head = page
        .split_once("<div class=\"page-head clients-head\">")
        .map(|(_, rest)| rest.split_once("</div>").map_or(rest, |(head, _)| head))
        .unwrap_or_default();
    let h1 = head.find("<h1>API clients</h1>").unwrap_or_default();
    let button = head
        .find("<a class=\"btn btn-secondary\" href=\"/clients/new\">Add client</a>")
        .unwrap_or_default();
    let intro = head.find("<p class=\"intro\">").unwrap_or_default();
    assert!(h1 < button && button < intro, "{head}");
}

/// 16. Every form on the list page carries the session's CSRF token in its
///     hidden field (the add page's form carries it too, checked by test 13).
#[tokio::test]
async fn forms_carry_the_csrf_token() {
    let app = app().await;
    app.admin.set_clients(Ok(canned()));
    let (_token, csrf) = login(&app).await;
    let page = body_text(
        send(
            &app.router,
            cookie_form(&_token, Method::GET, "/clients", ""),
        )
        .await,
    )
    .await;
    let forms = forms_of(&page);
    assert!(!forms.is_empty(), "{page}");
    for form in &forms {
        assert!(
            form.contains(&format!("name=\"csrf\" value=\"{csrf}\"")),
            "{form}"
        );
    }
}

/// The first `<fieldset ...>...</fieldset>` block of a form, if any.
fn fieldset_of(form: &str) -> Option<String> {
    let (_before, after) = form.split_once("<fieldset")?;
    let (body, _rest) = after.split_once("</fieldset>")?;
    Some(format!("<fieldset{body}</fieldset>"))
}

/// 17. The scope boxes of the client's page's form and the add page's form
///     sit inside a `fieldset` with the legend "Scopes"; the trusted box is
///     outside it (the add page's).
#[tokio::test]
async fn the_scope_boxes_sit_in_a_scopes_fieldset() {
    let (app, token, _page) = list_setup().await;
    let collector = client_page(&app, &token, "collector").await;
    let scopes = forms_of(&collector)
        .into_iter()
        .find(|form| form.contains("action=\"/clients/scopes\""))
        .unwrap_or_else(|| panic!("no scopes form: {collector}"));
    let fieldset = fieldset_of(&scopes).unwrap_or_else(|| panic!("no fieldset in the scopes form"));
    // the legend reads "What it may do" — the section's
    // head carries the same words.
    assert!(
        fieldset.contains("<legend class=\"visually-hidden\">What it may do</legend>"),
        "{fieldset}"
    );
    assert!(fieldset.contains("name=\"scope\""), "{fieldset}");
    assert!(!fieldset.contains("name=\"confirm\""), "{fieldset}");
    let new_page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/clients/new", ""),
        )
        .await,
    )
    .await;
    let add = forms_of(&new_page)
        .into_iter()
        .find(|form| form.contains("action=\"/clients/add\""))
        .unwrap_or_else(|| panic!("no add form: {new_page}"));
    let add_fieldset = fieldset_of(&add).unwrap_or_else(|| panic!("no fieldset in the add form"));
    // b: on the add form the legend reads "What it may
    // do".
    assert!(
        add_fieldset.contains("<legend>What it may do</legend>"),
        "{add_fieldset}"
    );
    assert!(add_fieldset.contains("name=\"scope\""), "{add_fieldset}");
    assert!(!add_fieldset.contains("name=\"trusted\""), "{add_fieldset}");
    assert!(add.contains("name=\"trusted\""), "{add}");
}

/// 18. Hostile names and plugin names are escaped inside the attributes too:
///    the hidden `name` value on the client's page and the checkbox `value`
///    carry only escaped text, and the word label carries the escaped plugin
///    name. The list's link to the name carries it percent-encoded.
#[tokio::test]
async fn hostile_names_and_plugin_names_are_escaped_in_attributes_too() {
    let app = app().await;
    app.admin.set_plugin_names(Ok(vec!["<b>x</b>".to_string()]));
    let hostile = view(
        "<script>alert(1)</script>",
        false,
        &["read"],
        "2026-12-07T10:00:00Z",
        None,
        None,
    );
    app.admin.set_clients(Ok(vec![hostile.clone()]));
    let (token, _csrf) = login(&app).await;
    let list = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/clients", ""),
        )
        .await,
    )
    .await;
    assert!(!list.contains("<script>alert(1)</script>"), "{list}");
    assert!(
        list.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{list}"
    );
    // the list's link to the odd name is the
    // percent-encoded address, written out here — not computed with a helper.
    assert!(
        list.contains("href=\"/clients/c/%3Cscript%3Ealert%281%29%3C%2Fscript%3E\""),
        "{list}"
    );
    // The client's page: the hidden name value, the checkbox value and the
    // word label all carry escaped text only.
    let page = body_text(
        send(
            &app.router,
            cookie_form(
                &token,
                Method::GET,
                "/clients/c/%3Cscript%3Ealert%281%29%3C%2Fscript%3E",
                "",
            ),
        )
        .await,
    )
    .await;
    assert!(!page.contains("<script>alert(1)</script>"), "{page}");
    assert!(
        page.contains("value=\"&lt;script&gt;alert(1)&lt;/script&gt;\""),
        "{page}"
    );
    assert!(!page.contains("plugin:<b>x</b>"), "{page}");
    assert!(
        page.contains("value=\"plugin:&lt;b&gt;x&lt;/b&gt;\""),
        "{page}"
    );
    // The box's word carries the hostile plugin name, escaped:
    // the options are built from the names, so every plugin gets its
    // word).
    assert!(
        page.contains(">Use the &lt;b&gt;x&lt;/b&gt; plugin</label>"),
        "{page}"
    );
}

/// 19. The name cell is the list's Title cell and carries the link
///    to the client's page: a long unbroken name wraps inside the column
///    instead of pushing the others away.
#[tokio::test]
async fn the_name_cell_carries_the_title_role() {
    let page = page().await;
    assert!(
        page.contains(
            "<td role=\"cell\" data-label=\"Name\" class=\"list-title\"><a href=\"/clients/c/hermes\">hermes</a></td>"
        ),
        "{page}"
    );
}

/// The clients list is always stacked: the wrapper
/// carries the `list-stacked` class, whose own width stays under the narrow
/// limit.
#[tokio::test]
async fn the_clients_list_is_always_stacked() {
    let page = page().await;
    assert!(
        page.contains("<div class=\"list-wrap list-stacked\">"),
        "{page}"
    );
}

/// 20. the trust cell is the tag — a Status cell with the words
///    "Sees sensitive items" when trusted, empty otherwise (the sheet hides
///    the empty cell).
#[tokio::test]
async fn the_trust_cell_carries_the_tag() {
    let page = page().await;
    assert!(
        page.contains(
            "<td role=\"cell\" data-label=\"Trust\" class=\"list-status\">Sees sensitive items</td>"
        ),
        "{page}"
    );
    assert!(
        page.contains("<td role=\"cell\" data-label=\"Trust\" class=\"list-status\"></td>"),
        "{page}"
    );
}
