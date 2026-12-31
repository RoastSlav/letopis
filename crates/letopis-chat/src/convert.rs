//! Pure mapping between twilight's models and core's chat types: what
//! arrives becomes an [`Inbound`], what goes out becomes Discord's message bodies.
//! No I/O here; the gateway and the listener do the talking.

use letopis_core::chat::{
    AnswerLine, Button, ButtonAction, CardAction, ChannelRef, Command, Inbound, InboundFile,
    InteractionRef, LineKind, MessageRef, Outbound,
};
use twilight_model::{
    application::interaction::{
        Interaction, InteractionData, InteractionType, application_command::CommandOptionValue,
    },
    channel::{
        Attachment, ChannelType,
        message::{
            Message, MessageFlags, component::Button as TwilightButton, component::Component,
        },
    },
    gateway::payload::incoming::MessageCreate,
    id::{Id, marker::MessageMarker},
    util::Timestamp as TwilightTimestamp,
};

use crate::split::{LIMIT, split_text};

/// Buttons per action row: Discord's limit.
const BUTTONS_PER_ROW: usize = 5;

/// The platform prefix of every Discord ref.
pub const PLATFORM: &str = "discord";

/// A Discord channel id as a typed ref (`discord:<id>`).
pub fn channel_ref(id: u64) -> ChannelRef {
    ChannelRef::on(PLATFORM, &id.to_string())
}

/// A gateway `MessageCreate` from the user in a DM becomes an [`Inbound::Message`];
/// anything else (a bot, a stranger, a server channel) is `None`. A message counts
/// as a DM when its `channel_type` is `Private`, or when Discord omits
/// `channel_type` and the message carries no guild. Attachments are not
/// downloaded here: the listener fills `files` in (see [`attachment_file`]).
pub fn message_inbound(event: &MessageCreate, owner_id: u64) -> Option<Inbound> {
    let message = &event.message;
    if message.author.bot || message.author.id.get() != owner_id {
        return None;
    }
    let is_dm = match event.channel_type {
        Some(ChannelType::Private) => true,
        // Discord may omit `channel_type`; a guild message always has a guild.
        None => message.guild_id.is_none(),
        _ => false,
    };
    if !is_dm {
        return None;
    }
    let channel = channel_ref(message.channel_id.get());
    Some(Inbound::Message {
        channel: channel.clone(),
        message: MessageRef {
            channel,
            id: message.id.get().to_string(),
        },
        text: message.content.clone(),
        files: Vec::new(),
        at: to_jiff(message.timestamp),
    })
}

/// One downloaded attachment as an [`InboundFile`]: the MIME type is the
/// attachment's content type (Discord's own guess), falling back to
/// `application/octet-stream`. `voice` comes from [`is_voice`]. The duration, when
/// Discord gives it (voice notes), is carried through for the silence check.
pub fn attachment_file(attachment: &Attachment, bytes: Vec<u8>, voice: bool) -> InboundFile {
    InboundFile {
        name: Some(attachment.filename.clone()),
        mime: attachment
            .content_type
            .clone()
            .unwrap_or_else(|| "application/octet-stream".to_string()),
        bytes,
        voice,
        duration_secs: attachment.duration_secs,
    }
}

/// Whether an attachment is a voice message: Discord flags voice-note messages
/// with [`MessageFlags::IS_VOICE_MESSAGE`], and the phone app's notes are audio
/// by content type.
pub fn is_voice(message: &Message, attachment: &Attachment) -> bool {
    message
        .flags
        .is_some_and(|flags| flags.contains(MessageFlags::IS_VOICE_MESSAGE))
        || attachment
            .content_type
            .as_deref()
            .is_some_and(|mime| mime.starts_with("audio/"))
}

/// An owner's slash command becomes an [`Inbound::Command`]; options arrive as
/// text (`/forget 2` → `n = "2"`). A subcommand arrives as its name with no
/// value and its parameters after it (`/tests remove 2` → `remove`, `n = "2"`).
pub fn command_inbound(interaction: &Interaction, owner_id: u64) -> Option<Inbound> {
    if !from_owner(interaction, owner_id) || interaction.kind != InteractionType::ApplicationCommand
    {
        return None;
    }
    let Some(InteractionData::ApplicationCommand(data)) = interaction.data.as_ref() else {
        return None;
    };
    let channel = channel_ref(interaction.channel.as_ref()?.id.get());
    Some(Inbound::Command {
        channel,
        command: Command {
            name: data.name.clone(),
            options: flatten_options(&data.options),
        },
        interaction: interaction_ref(interaction),
    })
}

/// Options as (name, text) pairs, subcommands flattened: the subcommand's name
/// carries no value, its parameters follow it.
fn flatten_options(
    options: &[twilight_model::application::interaction::application_command::CommandDataOption],
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for option in options {
        match &option.value {
            CommandOptionValue::SubCommand(nested)
            | CommandOptionValue::SubCommandGroup(nested) => {
                out.push((option.name.clone(), String::new()));
                out.extend(flatten_options(nested));
            }
            other => out.push((option.name.clone(), option_text(other))),
        }
    }
    out
}

/// An owner's button press becomes an [`Inbound::Button`]: the `custom_id`
/// decodes with [`ButtonAction::decode`], and the message the button sits on
/// gives the [`MessageRef`]. Unknown ids and strangers are `None`.
pub fn button_inbound(interaction: &Interaction, owner_id: u64) -> Option<Inbound> {
    if !from_owner(interaction, owner_id) || interaction.kind != InteractionType::MessageComponent {
        return None;
    }
    let Some(InteractionData::MessageComponent(data)) = interaction.data.as_ref() else {
        return None;
    };
    let action = ButtonAction::decode(&data.custom_id)?;
    let message = interaction.message.as_ref()?;
    let channel = channel_ref(message.channel_id.get());
    Some(Inbound::Button {
        channel: channel.clone(),
        message: MessageRef {
            channel,
            id: message.id.get().to_string(),
        },
        action,
        interaction: interaction_ref(interaction),
    })
}

/// Core buttons as Discord components: action rows of at most
/// [`BUTTONS_PER_ROW`] buttons each, every button's `custom_id` being its
/// [`ButtonAction::encode`], so a press decodes back to the same action.
pub fn button_components(buttons: &[Button]) -> Vec<Component> {
    button_components_in_rows(buttons, &[])
}

/// Core buttons as Discord components in the rows `rows` asks for
/// ([`Outbound::button_rows`]): each entry is one row's length. The rows are
/// used when they are non-empty, each is 1 to [`BUTTONS_PER_ROW`] and together they
/// cover exactly `buttons`; empty `rows` is the plain chunks of [`BUTTONS_PER_ROW`], and
/// rows that do not fit fall back to the chunks with a warning.
pub fn button_components_in_rows(buttons: &[Button], rows: &[usize]) -> Vec<Component> {
    button_rows(buttons, rows)
        .into_iter()
        .map(|row| {
            Component::ActionRow(twilight_model::channel::message::component::ActionRow {
                id: None,
                components: row.iter().map(button_component).collect(),
            })
        })
        .collect()
}

/// The rows `buttons` are laid out in, shared by Discord and Telegram: `rows` when it is
/// valid (see [`button_components_in_rows`]), else plain chunks of five.
pub fn button_rows<'a>(buttons: &'a [Button], rows: &[usize]) -> Vec<&'a [Button]> {
    let lengths: Vec<usize> = if rows.is_empty() {
        Vec::new()
    } else if rows.iter().all(|n| (1..=BUTTONS_PER_ROW).contains(n))
        && rows.iter().sum::<usize>() == buttons.len()
    {
        rows.to_vec()
    } else {
        tracing::warn!(
            rows = ?rows, buttons = buttons.len(),
            "button rows do not fit the buttons; laying them out in rows of five"
        );
        Vec::new()
    };
    let mut remaining = buttons;
    let mut out = Vec::new();
    let mut lengths = lengths.into_iter();
    while !remaining.is_empty() {
        let take = lengths
            .next()
            .unwrap_or(BUTTONS_PER_ROW)
            .min(remaining.len());
        let (row, rest) = remaining.split_at(take);
        remaining = rest;
        out.push(row);
    }
    out
}

/// The message an [`Outbound`] replies to, as Discord's snowflake, when set and
/// usable: `"0"` (which `Id::new` panics on) and non-numbers are `None` with a
/// warning — the message is sent without the reply reference (sending matters
/// more than threading).
pub fn reply_target(out: &Outbound) -> Option<Id<MessageMarker>> {
    let reply = out.reply_to.as_ref()?;
    reply
        .id
        .parse::<u64>()
        .ok()
        .and_then(Id::new_checked)
        .or_else(|| {
            tracing::warn!(
                id = %reply.id,
                "reply id is not a Discord id; sending without the reply reference"
            );
            None
        })
}

/// The parts an [`Outbound`]'s text splits into, at [`LIMIT`] on line breaks. When the
/// message carries typed answer lines, they are rendered first — stored
/// lines plain, estimates as "~… (guess)", ideas with 💡 — and the rendering splits.
pub fn split_outbound(out: &Outbound) -> Vec<String> {
    if out.lines.is_empty() {
        split_text(&out.text, LIMIT)
    } else {
        split_text(&render_answer_lines(&out.lines), LIMIT)
    }
}

/// The typed answer lines as Discord text: estimates read as guesses
/// ("~… (guess)"), ideas carry 💡, stored lines are plain.
pub(crate) fn render_answer_lines(lines: &[AnswerLine]) -> String {
    lines
        .iter()
        .map(|line| match line.kind {
            LineKind::Stored => line.text.clone(),
            LineKind::Estimate => format!("~{} (guess)", line.text),
            LineKind::Idea => format!("💡 {}", line.text),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One button: its label, its encoded action as the `custom_id`, and a style
/// that marks "done" buttons green.
fn button_component(button: &Button) -> Component {
    let style = match button.action {
        ButtonAction::Card {
            action: CardAction::Done,
            ..
        } => twilight_model::channel::message::component::ButtonStyle::Success,
        _ => twilight_model::channel::message::component::ButtonStyle::Secondary,
    };
    Component::Button(TwilightButton {
        custom_id: Some(button.action.encode()),
        disabled: false,
        emoji: None,
        id: None,
        label: Some(button.label.clone()),
        sku_id: None,
        style,
        url: None,
    })
}

/// A command option value as text; our commands only use integers and strings,
/// anything else becomes the empty string (the engine handles a bad `n`).
fn option_text(value: &CommandOptionValue) -> String {
    match value {
        CommandOptionValue::Integer(n) => n.to_string(),
        CommandOptionValue::Number(n) => n.to_string(),
        CommandOptionValue::String(s) => s.clone(),
        CommandOptionValue::Boolean(b) => b.to_string(),
        _ => String::new(),
    }
}

/// Whether the interaction came from the user and not a bot.
fn from_owner(interaction: &Interaction, owner_id: u64) -> bool {
    interaction
        .author()
        .is_some_and(|user| user.id.get() == owner_id && !user.bot)
}

/// The token pair that answers this interaction. The id carries the platform prefix, so the
/// chat router can dispatch the answer; the Discord gateway strips it again.
fn interaction_ref(interaction: &Interaction) -> InteractionRef {
    InteractionRef {
        id: format!("{PLATFORM}:{}", interaction.id.get()),
        token: interaction.token.clone(),
    }
}

/// Discord's timestamp (microseconds since the epoch) as a jiff [`Timestamp`].
fn to_jiff(timestamp: TwilightTimestamp) -> jiff::Timestamp {
    jiff::Timestamp::from_microsecond(timestamp.as_micros()).unwrap_or(jiff::Timestamp::UNIX_EPOCH)
}
