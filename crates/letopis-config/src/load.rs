//! Loading: parse the TOML, apply `LETOPIS_*` environment overrides, resolve secret
//! references, then validate (ARCHITECTURE.md §2, R8). The raw sections and their
//! builders live in the `raw` module.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use jiff::civil::Time;
use jiff::tz::TimeZone;
use serde::de::DeserializeOwned;

use crate::ConfigError;
use crate::ResolveMode;
use crate::channels::{Channels, RawChannels, build_channels};
use crate::env::apply_overrides;
use crate::model::{
    Answer, Api, Attention, Budget, Config, DEFAULT_RECALL_FLOOR, DEFAULT_SESSION_IDLE_MINUTES,
    Database, Discord, Dreaming, Embeddings, General, Ntfy, Pricing, Provider, ReasoningBudget,
    Roles, Schedule, Speech, Vault, Web,
};
use crate::raw::{
    RawAnswer, RawApi, RawAttention, RawBudget, RawDatabase, RawDiscord, RawDreaming,
    RawEmbeddings, RawGeneral, RawNtfy, RawPricing, RawProvider, RawReasoningBudget, RawRoles,
    RawSchedule, RawSearch, RawSpeech, RawVault, RawWeb, build_attention, build_budget,
    build_dreaming, build_pricing, build_provider, build_search,
};
use crate::secret::{self, Refs, SecretValues};
use crate::telegram::{RawTelegram, Telegram, build_telegram};
use crate::validate;

/// Loads the configuration from a TOML file, applying `LETOPIS_*` environment overrides.
///
/// # Errors
///
/// [`ConfigError::Read`] when the file cannot be read; [`ConfigError::Invalid`] when the
/// configuration is malformed or fails validation.
pub fn load(path: &Path) -> Result<Config, ConfigError> {
    let text = fs::read_to_string(path).map_err(|err| ConfigError::Read {
        path: path.display().to_string(),
        message: err.to_string(),
    })?;
    let env_vars: BTreeMap<String, String> = std::env::vars().collect();
    load_str(&text, &env_vars)
}

/// The same as [`load`], from text and an explicit environment (for tests: no real env
/// reads).
///
/// # Errors
///
/// [`ConfigError::Invalid`] when the configuration is malformed or fails validation.
pub fn load_str(toml_text: &str, env: &BTreeMap<String, String>) -> Result<Config, ConfigError> {
    let mut table: toml::Table = crate::toml_text::parse_table(toml_text)?;
    apply_overrides(&mut table, env);
    let secrets = SecretValues::new();
    finish(&table, &Refs::new(env, &secrets, ResolveMode::Strict))
}

/// Builds and validates the typed [`Config`] from a finished (merged, overridden) table.
pub(crate) fn finish(table: &toml::Table, refs: &Refs<'_>) -> Result<Config, ConfigError> {
    let config = build(table, refs)?;
    validate::validate(&config)?;
    Ok(config)
}

/// Turns the parsed (and overridden) table into the typed [`Config`], resolving secrets.
///
/// The steps below run in a fixed order — the first problem found is the one named in
/// the error — and `[web]` is built before the home list. Keep the order.
fn build(table: &toml::Table, refs: &Refs<'_>) -> Result<Config, ConfigError> {
    let (general, database, discord) = build_identity(table, refs)?;
    let Surfaces {
        telegram,
        web,
        channels,
        ntfy,
    } = build_surfaces(table, refs)?;
    let api = build_api(table)?;
    let (vault, speech, embeddings) = build_backends(table, refs)?;
    let providers = build_providers(table, refs)?;
    let roles = build_roles(table)?;
    let reasoning = build_reasoning(table)?;
    let (schedule, dreaming) = build_schedule(table)?;
    let (pricing, budget) = build_costs(table)?;
    let attention = build_attention_budget(table)?;
    let answer = build_answer(table)?;
    // The search section is optional: no backend configured means the
    // answer has no `web_search` tool and says plainly that it can't search.
    let search = match optional::<RawSearch>(table, "search")? {
        None => None,
        Some(raw) => Some(build_search(&raw, refs)?),
    };
    let plugins = crate::plugins::build_plugins(table.get("plugins"))?;
    let collector = crate::collector::build_collector(table.get("collector"))?;
    Ok(Config {
        general,
        database,
        discord,
        channels,
        telegram,
        ntfy,
        api,
        web,
        vault,
        speech,
        embeddings,
        providers,
        roles,
        reasoning,
        schedule,
        dreaming,
        pricing,
        budget,
        attention,
        answer,
        plugins,
        collector,
        search,
    })
}

/// The identity sections: `[general]`, `[database]`, `[discord]`.
fn build_identity(
    table: &toml::Table,
    refs: &Refs<'_>,
) -> Result<(General, Database, Discord), ConfigError> {
    let general_raw: RawGeneral = parse(section(table, "general")?, "general")?;
    let time_zone = TimeZone::get(&general_raw.time_zone).map_err(|_| ConfigError::Invalid {
        path: "general.time_zone".to_string(),
        message: "unknown time zone".to_string(),
    })?;
    let general = General {
        time_zone,
        data_dir: general_raw.data_dir,
    };

    let database_raw: RawDatabase = parse(section(table, "database")?, "database")?;
    let database = Database {
        url: secret::resolve("database.url", &database_raw.url, refs)?,
    };

    let discord_raw: RawDiscord = parse(section(table, "discord")?, "discord")?;
    let discord = Discord {
        token: secret::resolve("discord.token", &discord_raw.token, refs)?,
        owner_id: discord_raw.owner_id,
    };

    Ok((general, database, discord))
}

/// The chat surfaces built together: `[telegram]`, `[web]`, `[channels]`, `[ntfy]`.
///
/// `[web]` is built before the home list: `channels.home` may list `app` only when
/// the web section exists.
struct Surfaces {
    /// The Telegram bot, when the `[telegram]` section exists.
    telegram: Option<Telegram>,
    /// The web listener, when the `[web]` section exists.
    web: Option<Web>,
    /// The home list from `[channels]`, always built.
    channels: Channels,
    /// The ntfy notifier, when the `[ntfy]` section exists.
    ntfy: Option<Ntfy>,
}

fn build_surfaces(table: &toml::Table, refs: &Refs<'_>) -> Result<Surfaces, ConfigError> {
    let telegram_raw: Option<RawTelegram> = optional(table, "telegram")?;
    let telegram = telegram_raw
        .as_ref()
        .map(|raw| build_telegram(raw, refs))
        .transpose()?;

    let web = match optional::<RawWeb>(table, "web")? {
        None => None,
        Some(raw) => Some(Web {
            listen: raw.listen.parse().map_err(|e| ConfigError::Invalid {
                path: "web.listen".to_string(),
                message: format!("not an ip:port address ({e})"),
            })?,
        }),
    };

    let channels_raw: Option<RawChannels> = optional(table, "channels")?;
    let channels = build_channels(channels_raw.as_ref(), telegram.is_some(), web.is_some())?;

    let ntfy = match optional::<RawNtfy>(table, "ntfy")? {
        None => None,
        Some(raw) => Some(Ntfy {
            url: raw.url,
            topic: secret::resolve("ntfy.topic", &raw.topic, refs)?,
            token: raw
                .token
                .map(|token| secret::resolve("ntfy.token", &token, refs))
                .transpose()?,
        }),
    };

    Ok(Surfaces {
        telegram,
        web,
        channels,
        ntfy,
    })
}

/// The `[api]` section: the listener and its bounds.
fn build_api(table: &toml::Table) -> Result<Option<Api>, ConfigError> {
    let api = match optional::<RawApi>(table, "api")? {
        None => None,
        Some(raw) => Some(Api {
            listen: raw.listen.parse().map_err(|e| ConfigError::Invalid {
                path: "api.listen".to_string(),
                message: format!("not an ip:port address ({e})"),
            })?,
            recall_floor: match raw.recall_floor {
                None => DEFAULT_RECALL_FLOOR,
                Some(floor) if (0.0..=1.0).contains(&floor) => floor,
                Some(_) => {
                    return Err(ConfigError::Invalid {
                        path: "api.recall_floor".to_string(),
                        message: "must be between 0.0 and 1.0".to_string(),
                    });
                }
            },
            session_idle_minutes: match raw.session_idle_minutes {
                None => DEFAULT_SESSION_IDLE_MINUTES,
                Some(minutes) if (1..=720).contains(&minutes) => minutes,
                Some(_) => {
                    return Err(ConfigError::Invalid {
                        path: "api.session_idle_minutes".to_string(),
                        message: "must be between 1 and 720".to_string(),
                    });
                }
            },
            allowed_hosts: match raw.allowed_hosts {
                None => None,
                Some(hosts) if !hosts.is_empty() && hosts.iter().all(|h| !h.trim().is_empty()) => {
                    Some(hosts)
                }
                Some(_) => {
                    return Err(ConfigError::Invalid {
                        path: "api.allowed_hosts".to_string(),
                        message: "must be a non-empty list of non-empty host names".to_string(),
                    });
                }
            },
        }),
    };
    Ok(api)
}

/// The backends: `[vault]`, `[speech]`, `[embeddings]`.
fn build_backends(
    table: &toml::Table,
    refs: &Refs<'_>,
) -> Result<(Vault, Speech, Option<Embeddings>), ConfigError> {
    let vault_raw: RawVault = parse(section(table, "vault")?, "vault")?;
    let vault = Vault { dir: vault_raw.dir };

    let speech_raw: RawSpeech = parse(section(table, "speech")?, "speech")?;
    let speech = Speech {
        url: speech_raw.url,
        model: speech_raw.model,
        api_key: speech_raw
            .api_key
            .map(|key| secret::resolve("speech.api_key", &key, refs))
            .transpose()?,
    };

    let embeddings = match optional::<RawEmbeddings>(table, "embeddings")? {
        None => None,
        Some(raw) => Some(Embeddings {
            base_url: raw.base_url,
            model: raw.model,
            api_key: raw
                .api_key
                .map(|key| secret::resolve("embeddings.api_key", &key, refs))
                .transpose()?,
        }),
    };

    Ok((vault, speech, embeddings))
}

/// The `[providers]` map: one entry per provider, built and priced.
fn build_providers(
    table: &toml::Table,
    refs: &Refs<'_>,
) -> Result<BTreeMap<String, Provider>, ConfigError> {
    let mut providers = BTreeMap::new();
    if let Some(map) = section(table, "providers")?.as_table() {
        for (name, value) in map {
            let raw: RawProvider = parse(value, &format!("providers.{name}"))?;
            providers.insert(name.clone(), build_provider(name, raw, refs)?);
        }
    }
    Ok(providers)
}

/// The role chains: `[roles]`.
fn build_roles(table: &toml::Table) -> Result<Roles, ConfigError> {
    let roles_raw: RawRoles = parse(section(table, "roles")?, "roles")?;
    Ok(Roles {
        quick_pass: roles_raw.quick_pass,
        check: roles_raw.check,
        chat: roles_raw.chat,
        vision: roles_raw.vision,
        tidy: roles_raw.tidy,
        grader: roles_raw.grader,
        rerank: roles_raw.rerank,
        mentions: roles_raw.mentions,
    })
}

/// The per-role reasoning budgets: `[reasoning]`.
fn build_reasoning(table: &toml::Table) -> Result<BTreeMap<String, ReasoningBudget>, ConfigError> {
    let reasoning_raw: BTreeMap<String, RawReasoningBudget> =
        parse(section(table, "reasoning")?, "reasoning")?;
    Ok(reasoning_raw
        .into_iter()
        .map(|(role, raw)| {
            (
                role,
                ReasoningBudget {
                    max_output_tokens: raw.max_output_tokens,
                    timeout_secs: raw.timeout_secs,
                },
            )
        })
        .collect())
}

/// The timetable: `[schedule]` (with the legacy `tidy` fallback) and `[dreaming]`.
fn build_schedule(table: &toml::Table) -> Result<(Schedule, Dreaming), ConfigError> {
    let schedule_raw: RawSchedule = parse(section(table, "schedule")?, "schedule")?;
    let schedule = Schedule {
        morning: parse_time("schedule.morning", &schedule_raw.morning)?,
        morning_on_first_message: schedule_raw.morning_on_first_message,
        evening_review: parse_time("schedule.evening_review", &schedule_raw.evening_review)?,
    };
    // The old `[schedule] tidy` is gone: the dream job replaced it. The old key
    // is still read as a fallback for the quiet start, with a warning, so an old config
    // keeps working unchanged.
    let legacy_tidy = match schedule_raw.tidy {
        Some(value) => {
            let at = parse_time("schedule.tidy", &value)?;
            tracing::warn!(
                "[schedule] tidy is deprecated: the dream job runs in the quiet \
                 window instead; using it as the quiet start until you move it to \
                 [dreaming] quiet_start"
            );
            Some(at)
        }
        None => None,
    };
    let dreaming_raw: Option<RawDreaming> = optional(table, "dreaming")?;
    let dreaming = build_dreaming(dreaming_raw.as_ref(), legacy_tidy)?;
    Ok((schedule, dreaming))
}

/// The money: `[pricing]` and `[budget]`.
///
/// The pricing section is optional: every key has its default. The daily
/// LiteLLM download is on unless `[pricing] litellm = false` says otherwise.
/// The budget section is optional too: is
/// no hard cap by default; the soft number is $20 and the background reserve 0.2.
fn build_costs(table: &toml::Table) -> Result<(Pricing, Budget), ConfigError> {
    let pricing_raw: Option<RawPricing> = optional(table, "pricing")?;
    let pricing = build_pricing(pricing_raw.as_ref());

    let budget_raw: Option<RawBudget> = optional(table, "budget")?;
    let budget = build_budget(budget_raw.as_ref());

    Ok((pricing, budget))
}

/// The attention budget: `[attention]`. The daily asking budget has its
/// defaults.
fn build_attention_budget(table: &toml::Table) -> Result<Attention, ConfigError> {
    let attention_raw: Option<RawAttention> = optional(table, "attention")?;
    Ok(build_attention(attention_raw.as_ref()))
}

/// The answer context budget: `[answer]`. The context budget has its
/// default, sized for the answer model.
fn build_answer(table: &toml::Table) -> Result<Answer, ConfigError> {
    Ok(match optional::<RawAnswer>(table, "answer")? {
        None => Answer::default(),
        Some(raw) => Answer {
            context_tokens: raw
                .context_tokens
                .unwrap_or(Answer::default().context_tokens),
        },
    })
}

/// The named section as a table value, or an error naming the missing section.
fn section<'a>(table: &'a toml::Table, name: &str) -> Result<&'a toml::Value, ConfigError> {
    table
        .get(name)
        .filter(|value| value.is_table())
        .ok_or_else(|| ConfigError::Invalid {
            path: name.to_string(),
            message: format!("missing section [{name}]"),
        })
}

/// Deserializes one value into `T`, mapping errors to [`ConfigError::Invalid`] with `path`.
fn parse<T: DeserializeOwned>(value: &toml::Value, path: &str) -> Result<T, ConfigError> {
    value
        .clone()
        .try_into()
        .map_err(|err| ConfigError::Invalid {
            path: path.to_string(),
            message: scrub(&err),
        })
}

/// The text of a deserialization error without any value from the file (a value
/// may be a token): the key it names (the `in` line) and the expected type only.
fn scrub(err: &toml::de::Error) -> String {
    let text = err.to_string();
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    // An unknown or missing field names a key from the file, never a value.
    let what = if first.starts_with("missing field") || first.starts_with("unknown field") {
        first.to_string()
    } else if let Some((_, tail)) = first.rsplit_once(", expected ") {
        format!("expected {tail}")
    } else {
        "invalid value".to_string()
    };
    match lines.find(|line| line.starts_with("in `")) {
        Some(key) => format!("{what} {key}"),
        None => what,
    }
}

/// The optional section `name`, parsed into `T`, or `None` when the table holds no
/// such section.
fn optional<T: DeserializeOwned>(
    table: &toml::Table,
    name: &str,
) -> Result<Option<T>, ConfigError> {
    match table.get(name) {
        None => Ok(None),
        Some(value) => Ok(Some(parse(value, name)?)),
    }
}

/// Parses a `HH:MM` schedule time, mapping errors to [`ConfigError::Invalid`] with `path`.
pub(super) fn parse_time(path: &str, value: &str) -> Result<Time, ConfigError> {
    // The parser's error can echo the input, so it is not shown.
    Time::strptime("%H:%M", value).map_err(|_| ConfigError::Invalid {
        path: path.to_string(),
        message: "expected HH:MM".to_string(),
    })
}
