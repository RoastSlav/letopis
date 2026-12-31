//! The filing model's reply JSON, built here instead of hand-written: one builder
//! for the quick pass role's answer shape, so no test invents its own keys and the
//! builder cannot drift from the format the engine's `parse_filing` accepts.

use serde_json::{Value, json};

/// Builds the filing reply the quick pass model answers with.
///
/// [`FilingReply::new`] writes the keys the model always reads: `intent`, `question` (null
/// until [`FilingReply::question`] sets it), and the empty `items`, `people`,
/// `projects`, `updates`, `preferences` and `word_fixes` lists. `verdicts`,
/// `met` and the `self` key are written only when their setter runs — leaving a
/// key out and writing it empty are the same value to the model, except for
/// `verdicts`, where absent (`None`) and `[]` are different: a helper that sent
/// `"verdicts": []` must call [`FilingReply::verdicts`] with it.
#[derive(Debug, Clone)]
pub struct FilingReply {
    value: Value,
}

impl FilingReply {
    /// A reply with the given intent (`capture`, `question`, `both` or
    /// `chitchat`) and every list empty.
    pub fn new(intent: &str) -> Self {
        Self {
            value: json!({
                "intent": intent,
                "question": null,
                "items": [],
                "people": [],
                "projects": [],
                "updates": [],
                "preferences": [],
                "word_fixes": [],
            }),
        }
    }

    /// Sets the question to answer (intent `question` or `both`).
    pub fn question(&mut self, question: &str) -> &mut Self {
        self.value["question"] = json!(question);
        self
    }

    /// Files one new item, in the order the setters were called.
    pub fn item(&mut self, item: FilingItem) -> &mut Self {
        self.value["items"]
            .as_array_mut()
            .expect("items is always a list")
            .push(item.build());
        self
    }

    /// Sets the people list — each entry a person object with `name` and
    /// `facts` (aliases and sensitivity default when left out).
    pub fn people(&mut self, people: Value) -> &mut Self {
        self.value["people"] = people;
        self
    }

    /// Sets the updates list — each entry an update object with `item` and the
    /// fields that change.
    pub fn updates(&mut self, updates: Value) -> &mut Self {
        self.value["updates"] = updates;
        self
    }

    /// Sets the verdicts list. Absent leaves `verdicts` as `None` in the parsed
    /// reply; `json!([])` is `Some([])` — a different value the quick pass reads
    /// differently, so set it only when the helper meant it.
    pub fn verdicts(&mut self, verdicts: Value) -> &mut Self {
        self.value["verdicts"] = verdicts;
        self
    }

    /// Sets the `met` numbers: the WAITING ON items whose condition the message
    /// meets.
    pub fn met(&mut self, met: Value) -> &mut Self {
        self.value["met"] = met;
        self
    }

    /// Sets the `self` key — what the message says about the user themself.
    pub fn owner(&mut self, owner: Value) -> &mut Self {
        self.value["self"] = owner;
        self
    }

    /// The reply as JSON, ready for the scripted model.
    pub fn build(&self) -> Value {
        self.value.clone()
    }
}

/// One new item of a filing reply. Always carries every key the item shape
/// reads (`kind`, `title`, `details`, `person`, `project`, `strength`,
/// `waiting_on`, `due`, `url`, `price`, `topics`), so an item built here parses
/// the same as one hand-written with all keys null.
#[derive(Debug, Clone)]
pub struct FilingItem {
    value: Value,
}

impl FilingItem {
    /// One item of the given kind (`intention`, `task`, `event`, `decision`,
    /// `note` or `thing`) and title.
    pub fn new(kind: &str, title: &str) -> Self {
        Self {
            value: json!({
                "kind": kind,
                "title": title,
                "details": null,
                "person": null,
                "project": null,
                "strength": null,
                "waiting_on": null,
                "due": null,
                "url": null,
                "price": null,
                "topics": [],
            }),
        }
    }

    /// Sets the context worth keeping.
    pub fn details(mut self, details: Option<&str>) -> Self {
        self.value["details"] = json!(details);
        self
    }

    /// Sets who the item is for or about, by name.
    pub fn person(mut self, person: &str) -> Self {
        self.value["person"] = json!(person);
        self
    }

    /// Sets the project it belongs to, by name.
    pub fn project(mut self, project: &str) -> Self {
        self.value["project"] = json!(project);
        self
    }

    /// Sets the due anchor: `YYYY-MM-DD` or one of the due shapes, never a
    /// copied phrase.
    pub fn due(mut self, due: &str) -> Self {
        self.value["due"] = json!(due);
        self
    }

    /// Sets the link, when the item is about a page.
    pub fn url(mut self, url: &str) -> Self {
        self.value["url"] = json!(url);
        self
    }

    /// Sets whether the user's words about this item are sensitive personal
    /// data; left out, the item parses as not sensitive.
    pub fn sensitive(mut self, sensitive: bool) -> Self {
        self.value["sensitive"] = json!(sensitive);
        self
    }

    /// The item as JSON.
    pub fn build(&self) -> Value {
        self.value.clone()
    }
}
