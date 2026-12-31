//! The pure mapping tests: twilight models in, core chat types out. No
//! network, no Discord — the fixtures are built by hand or deserialized from JSON.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]
// The `Message` struct literal must name every field, including the deprecated
// `interaction` one; setting it to `None` is the only way to build the fixture.
#![allow(
    deprecated,
    reason = "Message has a deprecated field that must be initialised"
)]

use letopis_chat::convert::{
    attachment_file, button_components, button_components_in_rows, button_inbound, command_inbound,
    is_voice, message_inbound, reply_target, split_outbound,
};
use letopis_core::change::UndoTarget;
use letopis_core::chat::{
    AnswerLine, Button, ButtonAction, CardAction, ChannelRef, Command, Inbound, InteractionRef,
    LineKind, MessageRef, Outbound,
};
use letopis_core::ids::{ChangeId, ItemId, RunId};
use twilight_model::{
    application::interaction::Interaction,
    channel::{
        Attachment, ChannelType,
        message::{Message, MessageFlags, MessageType, component::Component},
    },
    gateway::payload::incoming::MessageCreate,
    id::Id,
    user::User,
    util::Timestamp,
};

const OWNER: u64 = 42;

/// A plain (non-bot) user with the given id.
fn user(id: u64) -> User {
    User {
        accent_color: None,
        avatar: None,
        avatar_decoration: None,
        avatar_decoration_data: None,
        banner: None,
        bot: false,
        discriminator: 0,
        email: None,
        flags: None,
        global_name: Some("owner".to_string()),
        id: Id::new_checked(id).expect("fixture ids are non-zero"),
        locale: None,
        mfa_enabled: None,
        name: "owner".to_string(),
        premium_type: None,
        primary_guild: None,
        public_flags: None,
        system: None,
        verified: None,
    }
}

/// A text message in a DM channel `channel_id`, from `author`.
fn message(author: User, channel_id: u64, id: u64, content: &str) -> Message {
    Message {
        activity: None,
        application: None,
        application_id: None,
        attachments: Vec::new(),
        author,
        call: None,
        channel_id: Id::new_checked(channel_id).expect("fixture ids are non-zero"),
        components: Vec::new(),
        content: content.to_string(),
        edited_timestamp: None,
        embeds: Vec::new(),
        flags: None,
        guild_id: None,
        id: Id::new_checked(id).expect("fixture ids are non-zero"),
        interaction: None,
        kind: MessageType::Regular,
        member: None,
        mention_channels: Vec::new(),
        mention_everyone: false,
        mention_roles: Vec::new(),
        mentions: Vec::new(),
        message_snapshots: Vec::new(),
        pinned: false,
        poll: None,
        reactions: Vec::new(),
        reference: None,
        role_subscription_data: None,
        sticker_items: Vec::new(),
        referenced_message: None,
        timestamp: Timestamp::from_micros(1_700_000_000_000_000).unwrap(),
        thread: None,
        tts: false,
        webhook_id: None,
        interaction_metadata: None,
    }
}

/// A DM `MessageCreate` around `message`.
fn dm(message: Message) -> MessageCreate {
    MessageCreate {
        channel_type: Some(ChannelType::Private),
        message,
    }
}

/// An audio attachment with Discord's voice-note content type.
fn voice_attachment() -> Attachment {
    Attachment {
        content_type: Some("audio/ogg".to_string()),
        duration_secs: Some(3.2),
        description: None,
        ephemeral: false,
        filename: "voice message.ogg".to_string(),
        flags: None,
        height: None,
        id: Id::new_checked(7).expect("fixture ids are non-zero"),
        placeholder: None,
        placeholder_version: None,
        proxy_url: "https://cdn.example/voice.ogg".to_string(),
        size: 12_345,
        title: None,
        url: "https://cdn.example/voice.ogg".to_string(),
        waveform: None,
        width: None,
    }
}

/// An owner's text DM becomes an `Inbound::Message` with the channel and message ids.
#[test]
fn text_dm_becomes_inbound_message() {
    let msg = message(user(OWNER), 5001, 1001, "hello Bayun");
    let inbound = message_inbound(&dm(msg), OWNER).expect("the owner's DM is inbound");
    let Inbound::Message {
        channel,
        message,
        text,
        files,
        at,
    } = inbound
    else {
        panic!("expected a message");
    };
    assert_eq!(channel, ChannelRef("discord:5001".to_string()));
    assert_eq!(
        message,
        MessageRef {
            channel: ChannelRef("discord:5001".to_string()),
            id: "1001".to_string(),
        }
    );
    assert_eq!(text, "hello Bayun");
    assert!(files.is_empty(), "attachments arrive with their bytes");
    assert_eq!(at.as_second(), 1_700_000_000);
}

/// A voice-message attachment becomes `InboundFile { voice: true, mime: "audio/ogg"     duration_secs: None,
/// A voice-message attachment becomes `InboundFile { voice: true, mime: "audio/ogg" }`.
#[test]
fn voice_attachment_becomes_inbound_file() {
    let mut msg = message(user(OWNER), 5001, 1001, "");
    msg.flags = Some(MessageFlags::IS_VOICE_MESSAGE);
    let attachment = voice_attachment();
    assert!(
        is_voice(&msg, &attachment),
        "a flagged audio attachment is voice"
    );
    let file = attachment_file(
        &attachment,
        b"ogg-bytes".to_vec(),
        is_voice(&msg, &attachment),
    );
    assert!(file.voice);
    assert_eq!(file.mime, "audio/ogg");
    assert_eq!(file.name.as_deref(), Some("voice message.ogg"));
    assert_eq!(file.bytes, b"ogg-bytes");
}

/// A message from anyone but the user (or from a bot) is ignored.
#[test]
fn non_owner_message_is_ignored() {
    let stranger = message(user(43), 5001, 1001, "who are you");
    assert!(message_inbound(&dm(stranger), OWNER).is_none());
    let mut bot = message(user(99), 5001, 1002, "beep");
    bot.author.bot = true;
    assert!(message_inbound(&dm(bot), OWNER).is_none());
    let server = MessageCreate {
        channel_type: Some(ChannelType::GuildText),
        message: message(user(OWNER), 5001, 1003, "in a server"),
    };
    assert!(message_inbound(&server, OWNER).is_none(), "DMs only");
}

/// A DM whose `channel_type` Discord omitted still counts (a guild message
/// always carries a guild id); a group DM and a guild message do not.
#[test]
fn missing_channel_type_still_counts_as_a_dm() {
    let omitted = MessageCreate {
        channel_type: None,
        message: message(user(OWNER), 5001, 1001, "hey"),
    };
    assert!(
        message_inbound(&omitted, OWNER).is_some(),
        "no channel_type and no guild: a DM"
    );
    let mut in_guild = message(user(OWNER), 5001, 1002, "hey");
    in_guild.guild_id = Some(Id::new_checked(9).expect("fixture ids are non-zero"));
    let omitted_guild = MessageCreate {
        channel_type: None,
        message: in_guild,
    };
    assert!(
        message_inbound(&omitted_guild, OWNER).is_none(),
        "no channel_type but a guild: not a DM"
    );
    let group = MessageCreate {
        channel_type: Some(ChannelType::Group),
        message: message(user(OWNER), 5001, 1003, "hey"),
    };
    assert!(
        message_inbound(&group, OWNER).is_none(),
        "a group DM is not a DM"
    );
}

/// An `Outbound` with 7 buttons becomes two action rows (5 + 2), and every
/// `custom_id` decodes back to its `ButtonAction`.
#[test]
fn seven_buttons_make_two_rows_that_decode() {
    let actions = [
        ButtonAction::Card {
            item: ItemId::new(),
            action: CardAction::Done,
        },
        ButtonAction::Card {
            item: ItemId::new(),
            action: CardAction::NotNow,
        },
        ButtonAction::Card {
            item: ItemId::new(),
            action: CardAction::Drop,
        },
        ButtonAction::Undo(UndoTarget::Change(ChangeId::new())),
        ButtonAction::Undo(UndoTarget::Run(RunId::new())),
        ButtonAction::Card {
            item: ItemId::new(),
            action: CardAction::Done,
        },
        ButtonAction::Undo(UndoTarget::Run(RunId::new())),
    ];
    let buttons: Vec<Button> = actions
        .iter()
        .enumerate()
        .map(|(i, action)| Button {
            label: format!("button {i}"),
            action: *action,
        })
        .collect();
    let out = Outbound {
        buttons,
        ..Outbound::text(ChannelRef("5001".to_string()), "cards")
    };
    let rows = button_components(&out.buttons);
    assert_eq!(rows.len(), 2, "7 buttons are two rows");
    assert!(matches!(rows[0], Component::ActionRow(_)));
    let Component::ActionRow(first) = &rows[0] else {
        panic!("expected an action row");
    };
    let Component::ActionRow(second) = &rows[1] else {
        panic!("expected an action row");
    };
    assert_eq!(first.components.len(), 5, "a row holds five buttons");
    assert_eq!(second.components.len(), 2, "the second row holds the rest");
    let mut decoded: Vec<ButtonAction> = Vec::new();
    for row in &rows {
        let Component::ActionRow(row) = row else {
            panic!("expected an action row");
        };
        for component in &row.components {
            let Component::Button(button) = component else {
                panic!("expected a button");
            };
            decoded.push(ButtonAction::decode(button.custom_id.as_deref().unwrap()).unwrap());
        }
    }
    assert_eq!(decoded, actions, "every custom_id decodes back");
}

/// A 4000-character text splits into three parts on line breaks.
#[test]
fn four_thousand_chars_split_in_three() {
    let line = "y".repeat(99) + "\n";
    let text: String = line.repeat(40);
    let out = Outbound::text(ChannelRef("5001".to_string()), text);
    let parts = split_outbound(&out);
    assert_eq!(parts.len(), 3);
    assert!(parts.iter().all(|p| p.chars().count() <= 1900));
}

/// A message with typed answer lines renders them visibly differently —
/// stored lines plain, estimates as "~… (guess)", ideas with 💡.
#[test]
fn typed_answer_lines_render_as_guesses_and_ideas() {
    let out = Outbound {
        lines: vec![
            AnswerLine {
                kind: LineKind::Stored,
                text: "the bike is in the garage".to_string(),
            },
            AnswerLine {
                kind: LineKind::Estimate,
                text: "usually around 15 €".to_string(),
            },
            AnswerLine {
                kind: LineKind::Idea,
                text: "a soldering kit".to_string(),
            },
        ],
        ..Outbound::text(ChannelRef("5001".to_string()), "clean text")
    };
    let parts = split_outbound(&out);
    assert_eq!(parts.len(), 1);
    assert_eq!(
        parts[0],
        "the bike is in the garage\n~usually around 15 € (guess)\n💡 a soldering kit"
    );
}

/// Without typed lines the plain text splits as before — the typed rendering changes
/// nothing for the messages that are not tagged answers.
#[test]
fn a_message_without_lines_renders_plain() {
    let out = Outbound::text(ChannelRef("5001".to_string()), "just text");
    let parts = split_outbound(&out);
    assert_eq!(parts, vec!["just text".to_string()]);
}

/// When the message carries typed lines, Discord renders the lines
/// and not the plain text — the text is only the fallback. That is why the engine
/// filters and caps before typing the lines: whatever passes the rule reaches Discord
/// through the lines.
#[test]
fn typed_lines_replace_the_plain_text() {
    let out = Outbound {
        lines: vec![AnswerLine {
            kind: LineKind::Stored,
            text: "the safe line".to_string(),
        }],
        ..Outbound::text(ChannelRef("5001".to_string()), "https://invented.example")
    };
    let parts = split_outbound(&out);
    assert_eq!(parts, vec!["the safe line".to_string()]);
}

/// A reply target is a usable Discord snowflake or nothing: `"42"` is the reply
/// id, `"0"` (which `Id::new` panics on) and a non-number are dropped — the
/// message is sent without the reply reference.
#[test]
fn reply_target_is_a_checked_snowflake_or_none() {
    let reply = |id: &str| Outbound {
        reply_to: Some(MessageRef {
            channel: ChannelRef("5001".to_string()),
            id: id.to_string(),
        }),
        ..Outbound::text(ChannelRef("5001".to_string()), "answer")
    };
    assert_eq!(reply_target(&reply("42")).unwrap().get(), 42);
    assert!(
        reply_target(&reply("0")).is_none(),
        "zero is refused, never panicked"
    );
    assert!(
        reply_target(&reply("nope")).is_none(),
        "a non-number is refused"
    );
}

/// The interaction JSON every test below starts from, minus what it adds.
fn interaction_json() -> serde_json::Value {
    serde_json::json!({
        "id": "777",
        "application_id": "9",
        "token": "tok",
        "attachment_size_limit": 10485760,
        "authorizing_integration_owners": {},
        "user": {
            "id": "42",
            "username": "owner",
            "discriminator": "0",
            "bot": false,
            "avatar": null,
        },
    })
}

/// An owner's `/forget 2` becomes `Inbound::Command` with the option as text.
#[test]
fn owner_command_becomes_inbound_command() {
    let mut json = interaction_json();
    json["type"] = serde_json::json!(2);
    json["channel"] = serde_json::json!({ "id": "5001", "type": 1 });
    json["data"] = serde_json::json!({
        "id": "1",
        "type": 1,
        "name": "forget",
        "options": [{ "name": "n", "type": 4, "value": 2 }],
    });
    let interaction: Interaction = serde_json::from_value(json).unwrap();
    let inbound = command_inbound(&interaction, OWNER).expect("the owner's command is inbound");
    let Inbound::Command {
        channel,
        command,
        interaction: ref_out,
    } = inbound
    else {
        panic!("expected a command");
    };
    assert_eq!(channel, ChannelRef("discord:5001".to_string()));
    assert_eq!(
        command,
        Command {
            name: "forget".to_string(),
            options: vec![("n".to_string(), "2".to_string())],
        }
    );
    assert_eq!(
        ref_out,
        InteractionRef {
            id: "discord:777".to_string(),
            token: "tok".to_string(),
        }
    );
    // A stranger's command is ignored.
    assert!(command_inbound(&interaction, 43).is_none());
}

/// An owner's `/tests remove 2` becomes `Inbound::Command` with the
/// subcommand flattened: `remove` (no value) followed by its `n`.
#[test]
fn a_subcommand_flattens_into_its_name_and_parameters() {
    let mut json = interaction_json();
    json["type"] = serde_json::json!(2);
    json["channel"] = serde_json::json!({ "id": "5001", "type": 1 });
    json["data"] = serde_json::json!({
        "id": "1",
        "type": 1,
        "name": "tests",
        "options": [{
            "name": "remove",
            "type": 1,
            "options": [{ "name": "n", "type": 4, "value": 2 }],
        }],
    });
    let interaction: Interaction = serde_json::from_value(json).unwrap();
    let inbound = command_inbound(&interaction, OWNER).expect("the owner's command is inbound");
    let Inbound::Command { command, .. } = inbound else {
        panic!("expected a command");
    };
    assert_eq!(
        command,
        Command {
            name: "tests".to_string(),
            options: vec![
                ("remove".to_string(), String::new()),
                ("n".to_string(), "2".to_string()),
            ],
        }
    );
}

/// An owner's undo-button press becomes `Inbound::Button` with the decoded action.
#[test]
fn owner_button_press_becomes_inbound_button() {
    let run = RunId::new();
    let mut json = interaction_json();
    json["type"] = serde_json::json!(3);
    json["message"] = serde_json::json!({
        "id": "1001",
        "channel_id": "5001",
        "author": {
            "id": "9",
            "username": "bayun",
            "discriminator": "0",
            "bot": true,
            "avatar": null,
        },
        "content": "filed 2 items",
        "timestamp": "2026-12-09T10:00:00.000000+00:00",
        "edited_timestamp": null,
        "tts": false,
        "mention_everyone": false,
        "mentions": [],
        "mention_roles": [],
        "attachments": [],
        "embeds": [],
        "reactions": [],
        "pinned": false,
        "type": 0,
    });
    json["data"] = serde_json::json!({
        "id": "1",
        "component_type": 2,
        "custom_id": format!("ur:{run}"),
    });
    let interaction: Interaction = serde_json::from_value(json).unwrap();
    let inbound = button_inbound(&interaction, OWNER).expect("the owner's press is inbound");
    let Inbound::Button {
        channel,
        message,
        action,
        ..
    } = inbound
    else {
        panic!("expected a button");
    };
    assert_eq!(channel, ChannelRef("discord:5001".to_string()));
    assert_eq!(message.id, "1001");
    assert_eq!(action, ButtonAction::Undo(UndoTarget::Run(run)));
    // A stranger's press is ignored, and so is an unknown custom_id.
    assert!(button_inbound(&interaction, 43).is_none());
}

/// Nine buttons with a [3, 3, 3] layout: three action rows of three, in order.
#[test]
fn button_rows_lay_the_buttons_out_as_asked() {
    let rows = row_lengths(&nine_buttons(), &[3, 3, 3]);
    assert_eq!(rows, vec![3, 3, 3]);
}

/// Rows that do not add up to the buttons, or have a row over five or empty, fall
/// back to the chunks of five.
#[test]
fn bad_button_rows_fall_back_to_chunks_of_five() {
    let buttons = nine_buttons();
    assert_eq!(row_lengths(&buttons, &[3, 3]), vec![5, 4], "sum too small");
    assert_eq!(
        row_lengths(&buttons, &[3, 3, 3, 3]),
        vec![5, 4],
        "sum too big"
    );
    assert_eq!(
        row_lengths(&buttons, &[6, 3]),
        vec![5, 4],
        "a row over five"
    );
    assert_eq!(row_lengths(&buttons, &[0, 9]), vec![5, 4], "an empty row");
    assert_eq!(
        row_lengths(&buttons, &[]),
        vec![5, 4],
        "no rows is the default"
    );
}

fn nine_buttons() -> Vec<Button> {
    (0..9)
        .map(|i| Button {
            label: format!("button {i}"),
            action: ButtonAction::Card {
                item: ItemId::new(),
                action: CardAction::Done,
            },
        })
        .collect()
}

fn row_lengths(buttons: &[Button], rows: &[usize]) -> Vec<usize> {
    button_components_in_rows(buttons, rows)
        .iter()
        .map(|row| match row {
            Component::ActionRow(row) => row.components.len(),
            _ => 0,
        })
        .collect()
}
