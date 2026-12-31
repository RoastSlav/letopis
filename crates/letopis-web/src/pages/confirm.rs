//! The confirm page's one shell: the question a page asks
//! before it does what cannot be undone — the question in the `h1`, one or two
//! plain sentences saying what will happen, the real form with the action's own
//! hidden fields and its button, and Cancel as a link back. The pages that use
//! it stand beside their action: [`crate::pages::clients::confirm`],
//! [`crate::pages::trust`] and [`crate::pages::settings::apply`]. Nothing here
//! changes anything: every changing call is the form's `POST`.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use maud::{Markup, html};

use crate::layout::{self, Ctx, Nav};

/// The cap [`safe_next`](crate::login::safe_next) keeps on a `next` value: an
/// address over it is no `next` at all, so the list page stands in its place.
const MAX_NEXT: usize = 200;

/// The confirm page: `question` in the `h1` — the thing's name comes from the
/// looked-up record, never from the query — `text` the one or two sentences, in
/// the text colour: they are the most important words on the page. The form and
/// the Cancel link stand on one row below them, button first, and the row wraps
/// on the phone (`.confirm-actions`, pages.css). `title` with `nav` are the
/// page's own area, so the title and the menu say where the user stands.
#[must_use]
pub fn page(
    ctx: &Ctx,
    title: &str,
    nav: Nav,
    question: Markup,
    text: Markup,
    form: Markup,
    cancel: &str,
) -> Response {
    let body = html! {
        h1 { (question) }
        p class="confirm-text" { (text) }
        div class="confirm-actions" {
            (form)
            a class="btn btn-quiet" href=(cancel) { "Cancel" }
        }
    };
    layout::page(ctx, title, Some(nav), body).into_response()
}

/// The plain 404 of a confirm page whose name cannot be confirmed: the record
/// is gone, is revoked, or the name is too long. The name never reaches the page
/// or the log above debug; the error layer turns the plain answer into the page.
#[must_use]
pub fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not found").into_response()
}

/// The step-up's `next` for a confirm page: `address` when it stays under
/// [`MAX_NEXT`] bytes, the `list` page when it does not — the user lands on the
/// list, never on `/` with nothing to do.
#[must_use]
pub fn next(address: &str, list: &str) -> String {
    if address.len() <= MAX_NEXT {
        address.to_string()
    } else {
        list.to_string()
    }
}
