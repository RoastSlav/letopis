//! The one list component: every list page renders its table through
//! [`list`] — a table when the list's place is wide enough, stacked rows when
//! it is narrow: the list decides by its own width (its container), not the
//! window's. A column is a [`Col`] with a [`Role`]; the role gives each cell
//! its look and its place in the narrow row (the styles live in
//! `assets/css/lists.css`, the hidden block in `assets/css/base.css`). No page
//! draws its own table.

use maud::{Markup, html};

/// What a column shows: the role gives the cell its class, its wide look and
/// its place in the narrow stacked row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The row's heading: takes the free width, weight 600 in the narrow row,
    /// no label beside it.
    Title,
    /// Ordinary text: wraps long words by its role.
    Text,
    /// A number: right-aligned with tabular figures.
    Num,
    /// A date: never wraps.
    Date,
    /// A state word: on the heading's line at the right in the narrow row.
    Status,
    /// The row's buttons: last and full width in the narrow row, wrapping;
    /// their content stands in a `div.list-buttons`, so the forms sit beside
    /// each other and the cell stays a table cell in the wide look.
    Actions,
}

impl Role {
    /// The cell's class for the role.
    fn class(self) -> &'static str {
        match self {
            Self::Title => "list-title",
            Self::Text => "list-text",
            Self::Num => "list-num",
            Self::Date => "list-date",
            Self::Status => "list-status",
            Self::Actions => "list-actions",
        }
    }
}

/// One column: the label the narrow look's label-value lines read and screen
/// readers hear, and the role that gives the cells their look.
pub struct Col {
    /// The column's label; each cell carries it as its `data-label`.
    pub label: &'static str,
    /// The column's role.
    pub role: Role,
    /// The narrow row shows this column's cells without their label
    /// (e): the cell reads on its own — the column keeps
    /// its head on wide screens.
    pub bare: bool,
}

impl Col {
    /// A column over the label and the role, not bare: the
    /// same as the literal, one line to write.
    #[must_use]
    pub const fn new(label: &'static str, role: Role) -> Self {
        Self {
            label,
            role,
            bare: false,
        }
    }

    /// The same column bare: its cells carry no label in the
    /// narrow look, the head keeps its label.
    #[must_use]
    pub const fn bare(self) -> Self {
        Self {
            label: self.label,
            role: self.role,
            bare: true,
        }
    }
}

/// The list: `div.list-wrap > table.list` with a visually hidden caption, one
/// `th scope="col"` per column and one `td` per cell, each cell carrying its
/// column's `data-label` and its role's class. The roles are written out
/// (`role="…"`) because the narrow look's `display: block` takes the table's
/// meaning away in some browsers. A row with the wrong number of cells is a
/// `debug_assert`.
#[must_use]
pub fn list(caption: &str, cols: &[Col], rows: Vec<Vec<Markup>>) -> Markup {
    build(caption, cols, rows, "list-wrap")
}

/// [`list`] for a table that cannot fit its place — more than six number
/// columns, the usage models table: it scrolls in its own box, whose shadow
/// marks the cut edge. Nothing in a list rides a `z-index` of 5 or more: the
/// phone's bars stand there.
#[must_use]
pub fn list_scrolling(caption: &str, cols: &[Col], rows: Vec<Vec<Markup>>) -> Markup {
    build(caption, cols, rows, "list-wrap list-scroll")
}

/// [`list`] for a row that carries actions: the
/// title gives up half its share — 20 % instead of 40 %, the wrapper's
/// `list-compact` class — so the row's buttons stand beside it and the table
/// does not scroll sideways.
#[must_use]
pub fn list_compact(caption: &str, cols: &[Col], rows: Vec<Vec<Markup>>) -> Markup {
    build(caption, cols, rows, "list-wrap list-compact")
}

/// [`list`] for a list that is always stacked (the
/// clients): four fields and no form in any row are never a good
/// table — the wrapper takes the full column like every other list, and the
/// stacked look stands by its own class in the sheet, also at full width.
#[must_use]
pub fn list_stacked(caption: &str, cols: &[Col], rows: Vec<Vec<Markup>>) -> Markup {
    build(caption, cols, rows, "list-wrap list-stacked")
}

/// [`list`] for a table whose text columns share the free width and whose
/// number columns take what they need: the usage models table —
/// Task and Model split the width the numbers leave, and "in / out" stays on
/// one line from 52rem up.
#[must_use]
pub fn list_split(caption: &str, cols: &[Col], rows: Vec<Vec<Markup>>) -> Markup {
    build(caption, cols, rows, "list-wrap list-split")
}

/// The empty state of a list: one muted sentence that says what
/// will appear here and how it gets there, and at most one link. No table
/// header, no drawing — the list component's place, not a table's.
#[must_use]
pub fn empty(what: &str, how: &str, link: Option<(&str, &str)>) -> Markup {
    html! {
        p class="empty" {
            (what)
            @if !how.is_empty() {
                " " (how)
            }
            @if let Some((text, href)) = link {
                " " a href=(href) { (text) }
            }
        }
    }
}

/// The one build: `wrap` picks the wrapper's classes.
fn build(caption: &str, cols: &[Col], rows: Vec<Vec<Markup>>, wrap: &str) -> Markup {
    let body: Vec<Markup> = rows
        .into_iter()
        .map(|row| {
            debug_assert_eq!(
                row.len(),
                cols.len(),
                "a list row has {} cells for {} columns",
                row.len(),
                cols.len()
            );
            html! {
                tr role="row" {
                    @for (col, cell) in cols.iter().zip(&row) {
                        td role="cell" data-label=(col.label) class=(cell_class(col)) {
                            (cell_content(col, cell))
                        }
                    }
                }
            }
        })
        .collect();
    html! {
        div class=(wrap) {
            table class="list" role="table" {
                caption class="visually-hidden" { (caption) }
                thead role="rowgroup" {
                    tr role="row" {
                        @for col in cols {
                            th role="columnheader" scope="col" class=(col.role.class()) {
                                (col.label)
                            }
                        }
                    }
                }
                tbody role="rowgroup" {
                    @for row in body {
                        (row)
                    }
                }
            }
        }
    }
}

/// The content of one cell: an Actions cell's content
/// stands in its own `div.list-buttons`, so the forms sit beside each other
/// and the cell stays a table cell in the wide look; nothing when the content
/// is empty — the cell keeps its `:empty`.
fn cell_content(col: &Col, content: &Markup) -> Markup {
    if col.role == Role::Actions && !content.0.is_empty() {
        html! {
            div class="list-buttons" { (content) }
        }
    } else {
        content.clone()
    }
}

/// The cell's classes (e): the role's class, and `list-bare`
/// when the column is bare — the narrow sheet's label rule stands off it.
fn cell_class(col: &Col) -> String {
    if col.bare {
        format!("{} list-bare", col.role.class())
    } else {
        col.role.class().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLS: [Col; 2] = [
        Col {
            label: "When",
            role: Role::Date,
            bare: false,
        },
        Col {
            label: "State",
            role: Role::Status,
            bare: false,
        },
    ];

    /// Every cell carries **its** column's label as its `data-label`: the label and the cell's content stand in one assertion, so
    /// swapped labels fail.
    #[test]
    fn a_list_labels_every_cell() {
        let markup = list(
            "Runs",
            &COLS,
            vec![vec![html! { "10:00" }, html! { "undone" }]],
        )
        .into_string();
        assert!(
            markup.contains("<td role=\"cell\" data-label=\"When\" class=\"list-date\">10:00</td>"),
            "{markup}"
        );
        assert!(
            markup.contains(
                "<td role=\"cell\" data-label=\"State\" class=\"list-status\">undone</td>"
            ),
            "{markup}"
        );
    }

    /// An empty cell renders nothing inside — the narrow look hides it with
    /// `:empty`.
    #[test]
    fn an_empty_cell_renders_nothing() {
        let markup = list(
            "Runs",
            &COLS,
            vec![vec![html! { "10:00" }, Markup::default()]],
        )
        .into_string();
        assert!(
            markup.contains("<td role=\"cell\" data-label=\"State\" class=\"list-status\"></td>"),
            "{markup}"
        );
    }

    /// The roles are written out, and the caption is the hidden block.
    #[test]
    fn the_roles_are_written_out() {
        let markup = list(
            "Runs",
            &COLS,
            vec![vec![html! { "10:00" }, html! { "undone" }]],
        )
        .into_string();
        for role in ["table", "rowgroup", "row", "columnheader", "cell"] {
            assert!(markup.contains(&format!("role=\"{role}\"")), "{markup}");
        }
        assert!(
            markup.contains("<caption class=\"visually-hidden\">Runs</caption>"),
            "{markup}"
        );
    }

    /// The header cell carries its column's role class too: the number header stands over its numbers.
    #[test]
    fn the_header_cell_carries_its_role_class() {
        let markup = list("Runs", &COLS, vec![]).into_string();
        assert!(
            markup
                .contains("<th role=\"columnheader\" scope=\"col\" class=\"list-date\">When</th>"),
            "{markup}"
        );
        assert!(
            markup.contains(
                "<th role=\"columnheader\" scope=\"col\" class=\"list-status\">State</th>"
            ),
            "{markup}"
        );
    }

    /// An Actions cell's content stands in its own `div.list-buttons` so the
    /// forms sit beside each other; an empty one stays empty — the cell keeps
    /// its `:empty`.
    #[test]
    fn actions_content_stands_in_its_own_div() {
        let cols = [Col {
            label: "Actions",
            role: Role::Actions,
            bare: false,
        }];
        let markup = list(
            "Rows",
            &cols,
            vec![
                vec![html! { button type="submit" { "Undo" } }],
                vec![Markup::default()],
            ],
        )
        .into_string();
        assert!(
            markup.contains("<td role=\"cell\" data-label=\"Actions\" class=\"list-actions\"><div class=\"list-buttons\">"),
            "{markup}"
        );
        assert!(markup.contains("</div></td>"), "{markup}");
        assert!(
            markup
                .contains("<td role=\"cell\" data-label=\"Actions\" class=\"list-actions\"></td>"),
            "{markup}"
        );
    }

    /// e: a bare column's cell carries `list-bare` beside
    /// its role's class — the phone's label rule stands off it — and a
    /// labelled column keeps its role's class alone, with its label.
    #[test]
    fn a_bare_column_marks_its_cells() {
        let cols = [
            Col {
                label: "What",
                role: Role::Text,
                bare: true,
            },
            Col {
                label: "When",
                role: Role::Date,
                bare: false,
            },
        ];
        let markup = list(
            "Runs",
            &cols,
            vec![vec![html! { "note" }, html! { "10:00" }]],
        )
        .into_string();
        assert!(
            markup.contains(
                "<td role=\"cell\" data-label=\"What\" class=\"list-text list-bare\">note</td>"
            ),
            "{markup}"
        );
        assert!(
            markup.contains("<td role=\"cell\" data-label=\"When\" class=\"list-date\">10:00</td>"),
            "{markup}"
        );
        // The head keeps its label on wide screens.
        assert!(
            markup
                .contains("<th role=\"columnheader\" scope=\"col\" class=\"list-text\">What</th>"),
            "{markup}"
        );
    }

    /// `list_scrolling` marks the wrapper for the shadowed sideways scroll.
    #[test]
    fn list_scrolling_marks_the_wrapper() {
        let markup = list_scrolling("Models", &COLS, vec![]).into_string();
        assert!(
            markup.contains("<div class=\"list-wrap list-scroll\">"),
            "{markup}"
        );
    }

    /// The compact variant marks the wrapper for the compact title:
    /// 20 % instead of 40 %, so the row's buttons fit beside it.
    #[test]
    fn the_compact_list_marks_its_wrapper() {
        let markup = list_compact("Clients", &COLS, vec![]).into_string();
        assert!(
            markup.contains("<div class=\"list-wrap list-compact\">"),
            "{markup}"
        );
    }

    /// The always-stacked variant marks the wrapper:
    /// the clients list keeps its own width under the narrow limit.
    #[test]
    fn the_stacked_list_marks_its_wrapper() {
        let markup = list_stacked("Clients", &COLS, vec![]).into_string();
        assert!(
            markup.contains("<div class=\"list-wrap list-stacked\">"),
            "{markup}"
        );
    }

    /// The split variant marks the wrapper: the usage models
    /// table — the text columns share the free width, the number columns take
    /// what they need.
    #[test]
    fn the_split_list_marks_its_wrapper() {
        let markup = list_split("Models", &COLS, vec![]).into_string();
        assert!(
            markup.contains("<div class=\"list-wrap list-split\">"),
            "{markup}"
        );
    }
}
