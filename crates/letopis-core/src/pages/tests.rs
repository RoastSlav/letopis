//! Tests for the pages domain: the caps, the scope keys, the built-in kinds and the
//! retraction rule.

use super::*;
use crate::ids::ItemId;
use crate::item::Topic;

/// A block citing `count` fresh items.
fn block(count: usize) -> PageBlock {
    PageBlock::new("a block", (0..count).map(|_| ItemId::new()).collect())
}

/// One section with one block citing one item; the item id comes back for tests.
fn section_with_one() -> (PageSection, ItemId) {
    let id = ItemId::new();
    (
        PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("likes black coffee", vec![id])],
        },
        id,
    )
}

#[test]
fn the_builtin_kinds_round_trip() {
    for kind in [BuiltIn::Person, BuiltIn::Me] {
        assert_eq!(BuiltIn::parse(kind.as_str()).unwrap(), kind);
    }
    assert!(
        BuiltIn::parse("waiting_money").is_err(),
        "no money kind any more"
    );
    assert!(BuiltIn::parse("nope").is_err());
}

#[test]
fn the_scope_keys_are_stable_and_one_per_scope() {
    let item = ItemId::new();
    assert_eq!(
        PageScope::Person { item }.scope_key(),
        format!("person:{item}")
    );
    assert_eq!(
        PageScope::Project { item }.scope_key(),
        format!("project:{item}")
    );
    assert_eq!(
        PageScope::Topic {
            topic: Topic::parse("home-lab").unwrap()
        }
        .scope_key(),
        "topic:home-lab"
    );
    assert_eq!(
        PageScope::WaitingOn {
            value: "money".to_string()
        }
        .scope_key(),
        "waiting:money"
    );
    assert_eq!(
        PageScope::Query {
            text: "the flat".to_string()
        }
        .scope_key(),
        "query:the flat"
    );
    assert_eq!(PageScope::Me.scope_key(), "me");
    // Two scopes of the same kind with different items are different pages.
    assert_ne!(
        PageScope::Person { item }.scope_key(),
        PageScope::Person {
            item: ItemId::new()
        }
        .scope_key()
    );
}

#[test]
fn a_free_text_scope_must_hold() {
    let ok = PageScope::WaitingOn {
        value: "money".to_string(),
    };
    assert!(ok.validate().is_ok());
    let blank = PageScope::Query {
        text: "  ".to_string(),
    };
    assert!(blank.validate().is_err());
    let long = PageScope::WaitingOn {
        value: "x".repeat(MAX_QUESTION_CHARS + 1),
    };
    assert!(long.validate().is_err());
    // The item scopes never carry free text.
    assert!(PageScope::Me.validate().is_ok());
}

#[test]
fn the_content_caps_hold() {
    let (section, _) = section_with_one();
    assert!(validate_content("Who is Mira?", std::slice::from_ref(&section)).is_ok());
    assert!(
        validate_content("", std::slice::from_ref(&section)).is_err(),
        "a page needs a question"
    );
    let long_question = "q".repeat(MAX_QUESTION_CHARS + 1);
    assert!(validate_content(&long_question, std::slice::from_ref(&section)).is_err());
    let long_name = PageSection {
        name: "n".repeat(MAX_SECTION_NAME_CHARS + 1),
        blocks: section.blocks.clone(),
    };
    assert!(validate_content("q", &[long_name]).is_err());
    let blank_name = PageSection {
        name: " ".to_string(),
        blocks: section.blocks.clone(),
    };
    assert!(validate_content("q", &[blank_name]).is_err());
    let long_text = PageSection {
        name: "Likes".to_string(),
        blocks: vec![PageBlock::new(
            "t".repeat(MAX_BLOCK_TEXT_CHARS + 1),
            vec![ItemId::new()],
        )],
    };
    assert!(validate_content("q", &[long_text]).is_err());
    let no_citations = PageSection {
        name: "Likes".to_string(),
        blocks: vec![PageBlock::new("t", Vec::new())],
    };
    assert!(validate_content("q", &[no_citations]).is_err());
    let many_sections: Vec<PageSection> = (0..MAX_SECTIONS + 1)
        .map(|i| PageSection {
            name: format!("s{i}"),
            blocks: Vec::new(),
        })
        .collect();
    assert!(validate_content("q", &many_sections).is_err());
    // The block total holds across sections too: three full sections (60 blocks) fit,
    // one block over the cap does not.
    let many_blocks: Vec<PageSection> = (0..3)
        .map(|_| PageSection {
            name: "s".to_string(),
            blocks: (0..MAX_BLOCKS_PER_SECTION).map(|_| block(1)).collect(),
        })
        .collect();
    assert!(validate_content("q", &many_blocks).is_ok(), "the caps fit");
    let mut over_all = many_blocks;
    over_all.push(PageSection {
        name: "extra".to_string(),
        blocks: vec![block(1)],
    });
    assert!(validate_content("q", &over_all).is_err(), "the total holds");
}

#[test]
fn retraction_removes_only_what_every_citation_died_on() {
    let (mut section, live) = section_with_one();
    let dead_all = ItemId::new();
    let dead_some = ItemId::new();
    section.blocks = vec![
        PageBlock::new("fully dead", vec![dead_all]),
        PageBlock::new("half dead", vec![dead_some, live]),
        PageBlock::new("untouched", vec![ItemId::new()]),
    ];
    let dead: HashSet<ItemId> = [dead_all, dead_some].into_iter().collect();
    let out = retract(std::slice::from_ref(&section), &dead).expect("something changed");
    assert_eq!(
        out.sections[0].blocks.len(),
        2,
        "the fully dead block goes, the rest stay"
    );
    assert!(
        out.sections[0].blocks[0].flagged,
        "the half dead block is flagged for the next refresh"
    );
    assert!(
        !out.sections[0].blocks[1].flagged,
        "the untouched block keeps its state"
    );
    assert!(out.flagged);
    // Nothing dead: no change at all.
    let none: HashSet<ItemId> = [ItemId::new()].into_iter().collect();
    assert!(retract(&[section], &none).is_none());
}

#[test]
fn a_section_whose_every_block_died_goes_too() {
    let (section, dead) = section_with_one();
    let dead: HashSet<ItemId> = [dead].into_iter().collect();
    let out = retract(&[section], &dead).expect("the section goes");
    assert!(out.sections.is_empty(), "no empty section stays behind");
}

/// A flag-only retraction is a change — a section whose every
/// block cites a dead item beside a live one still comes back as a retraction.
#[test]
fn a_flag_only_retraction_is_a_change() {
    let dead = ItemId::new();
    let live = ItemId::new();
    let section = PageSection {
        name: "Waiting".to_string(),
        blocks: vec![PageBlock::new("mixed waits", vec![dead, live])],
    };
    let dead: HashSet<ItemId> = [dead].into_iter().collect();
    let out = retract(std::slice::from_ref(&section), &dead).expect("the flag is a change");
    assert!(out.flagged, "the block is flagged");
    assert_eq!(out.sections[0].blocks.len(), 1, "the block stays");
    assert_eq!(out.sections[0].blocks[0].text, "mixed waits");
    assert!(out.sections[0].blocks[0].flagged);
    // Flagging it again changes nothing: the data is already there.
    assert!(retract(&out.sections, &dead).is_none());
}

#[test]
fn retraction_of_an_untouched_page_is_no_change() {
    let (section, _) = section_with_one();
    let dead: HashSet<ItemId> = [ItemId::new()].into_iter().collect();
    assert!(
        retract(&[section], &dead).is_none(),
        "no citation, no retraction"
    );
}

#[test]
fn the_page_counts_what_it_cites() {
    let (section, id) = section_with_one();
    let mut twice = section.clone();
    twice.blocks[0].based_on = vec![id, ItemId::new()];
    let page = KnowledgePage {
        id: crate::ids::PageId::new(),
        question: "q".to_string(),
        scope: PageScope::Me,
        built_in: Some(BuiltIn::Me),
        sections: vec![section.clone(), twice],
        sensitivity: Sensitivity::Normal,
        archived: false,
        archived_by: None,
        refreshed_at: None,
        version: 1,
        created_at: "2026-12-09T10:00:00Z".parse().unwrap(),
        updated_at: "2026-12-09T10:00:00Z".parse().unwrap(),
    };
    assert_eq!(page.block_count(), 2);
    assert_eq!(
        page.cited_items(),
        {
            let mut ids = vec![id];
            ids.extend(page.sections[1].blocks[0].based_on.iter().copied().skip(1));
            ids.sort_unstable();
            ids.dedup();
            ids
        },
        "the citations sort and dedup"
    );
}
