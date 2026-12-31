//! Integration tests for `letopis-config`: the example files, environment overrides, secret
//! references, and validation with paths.

use std::collections::BTreeMap;

use jiff::civil::Time;
use letopis_config::{Provider, SearchBackend, load_str};
use pretty_assertions::assert_eq;

/// The repo's example configuration.
const EXAMPLE: &str = include_str!("../../../letopis.example.toml");

/// The deploy example configuration.
const DEPLOY_EXAMPLE: &str = include_str!("../../../deploy/letopis.toml.example");

/// The deploy example ready to load in full: its "#> " lines (the database-side
/// sections, which the user usually stores in the database instead) are
/// uncommented, and its master key points at a temp file in `dir` (which must
/// hold a `master.key`).
fn deploy_example_for_load(dir: &std::path::Path) -> String {
    let text = DEPLOY_EXAMPLE.replace(
        "file:/run/secrets/letopis_master_key",
        &format!("file:{}", dir.join("master.key").display()),
    );
    text.lines()
        .map(|line| line.strip_prefix("#> ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The env the examples need: the variables their `env:` references point at, plus an
/// owner id override. No ntfy topic: the examples keep `[ntfy]` commented out.
fn base_env() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "LETOPIS_DATABASE_URL".to_string(),
            "postgres://letopis@db/letopis".to_string(),
        ),
        ("DISCORD_BOT_TOKEN".to_string(), "discord-token".to_string()),
        ("LETOPIS_DISCORD_OWNER_ID".to_string(), "42".to_string()),
        ("LLM_KEY".to_string(), "sk-test-12345".to_string()),
    ])
}

/// The `[providers.codex]` block the minimal configs below need: every role lists codex.
const CODEX_PROVIDER: &str = r#"[providers.codex]
kind = "codex"
binary = "codex"
"#;

/// A minimal config with codex-only roles and the given provider blocks, for tests that do
/// not need the repo's example.
fn config_with_providers(providers: &str) -> String {
    format!(
        r#"
[general]
time_zone = "Europe/Sofia"
data_dir = "/data"

[database]
url = "postgres://letopis@db/letopis"

[discord]
token = "tok"
owner_id = 42

{providers}

[vault]
dir = "/data/vault"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[reasoning]

[roles]
quick_pass = ["codex"]
check = ["codex"]
chat = ["codex"]
vision = ["codex"]
tidy = ["codex"]

[schedule]
morning = "08:30"
evening_review = "19:00"
"#
    )
}

// 1. The example loads: every role is Codex alone and the commented-out qwen block is
//    absent (the user runs on Codex only; an absent provider is valid).
#[test]
fn example_loads() {
    let config = load_str(EXAMPLE, &base_env()).unwrap();
    assert_eq!(config.roles.quick_pass, ["codex"]);
    assert_eq!(config.roles.check, ["codex"]);
    assert_eq!(config.roles.chat, ["codex"]);
    assert_eq!(config.roles.vision, ["codex"]);
    assert_eq!(config.roles.tidy, ["codex"]);
    assert_eq!(
        config.providers.len(),
        1,
        "only the codex provider is active: {:?}",
        config.providers.keys().collect::<Vec<_>>()
    );
    assert!(
        matches!(config.providers["codex"], Provider::Codex { .. }),
        "codex should be the Codex provider"
    );
    assert!(
        !config.providers.contains_key("qwen"),
        "the commented-out qwen block must not load"
    );
    assert_eq!(config.schedule.morning, Time::new(8, 30, 0, 0).unwrap());
}

// 2. LETOPIS_SCHEDULE_MORNING overrides the morning time.
#[test]
fn env_overrides_schedule_morning() {
    let mut env = base_env();
    env.insert("LETOPIS_SCHEDULE_MORNING".to_string(), "09:15".to_string());
    let config = load_str(EXAMPLE, &env).unwrap();
    assert_eq!(config.schedule.morning, Time::new(9, 15, 0, 0).unwrap());
}

// 3. A missing env secret fails naming the key and the variable.
#[test]
fn missing_env_secret_names_key_and_variable() {
    let mut env = base_env();
    env.remove("LETOPIS_DATABASE_URL");
    let err = load_str(EXAMPLE, &env).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("database.url"), "{message}");
    assert!(message.contains("LETOPIS_DATABASE_URL"), "{message}");
}

// 4. A file: secret is read, trailing newline trimmed. (The example's qwen block is
//    commented out, so this uses a minimal config with an OpenAI provider.)
#[test]
fn file_secret_is_read_and_trimmed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("llm-key");
    std::fs::write(&path, "s3cret-key\n").unwrap();
    let qwen = format!(
        r#"[providers.qwen]
kind = "openai"
base_url = "http://192.168.50.238:8080/v1"
api_key = "file:{}"
model = "qwen4-35b-a3b"
"#,
        path.display()
    );
    let toml_text = config_with_providers(&format!("{CODEX_PROVIDER}\n{qwen}"));
    let config = load_str(&toml_text, &BTreeMap::new()).unwrap();
    let Provider::OpenAi {
        api_key: Some(key), ..
    } = &config.providers["qwen"]
    else {
        panic!("qwen should be OpenAi with an api key");
    };
    assert_eq!(key.expose(), "s3cret-key");
}

// 5. An unknown provider in a role fails with the exact path and message —
//    and the typed name never comes back: the user may
//    have pasted a secret into the field, so the message names the configured
//    providers instead.
#[test]
fn unknown_provider_in_role_names_path_and_index() {
    let toml_text = EXAMPLE.replace("chat = [\"codex\"]", "chat = [\"codex\", \"nope\"]");
    let err = load_str(&toml_text, &base_env()).unwrap_err();
    assert_eq!(
        err.to_string(),
        "roles.chat[1]: names a provider that is not configured (configured: codex)"
    );
    assert!(!err.to_string().contains("nope"), "{err}");
}

// 6. An unknown key in [general] fails and names it.
#[test]
fn unknown_key_in_general_fails() {
    let toml_text = EXAMPLE.replace(
        "data_dir = \"/data\"",
        "data_dir = \"/data\"\nbogus_key = 1",
    );
    let err = load_str(&toml_text, &base_env()).unwrap_err();
    assert!(err.to_string().contains("bogus_key"), "{err}");
}

// 7. owner_id = 0 fails with the hint.
#[test]
fn owner_id_zero_fails_with_hint() {
    let mut env = base_env();
    env.remove("LETOPIS_DISCORD_OWNER_ID");
    let err = load_str(EXAMPLE, &env).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("set discord.owner_id"), "{message}");
    assert!(message.contains("Copy User ID"), "{message}");
}

// 8. Debug prints Secret(***) and never the secret's contents.
#[test]
fn secret_debug_does_not_leak() {
    let config = load_str(EXAMPLE, &base_env()).unwrap();
    let database_debug = format!("{:?}", config.database.url);
    assert!(!database_debug.contains("postgres"), "{database_debug}");
    assert_eq!(database_debug, "Secret(***)");
    // A provider's API key behaves the same. The example's qwen block is commented
    // out, so this uses a minimal config with one.
    let qwen = r#"[providers.qwen]
kind = "openai"
base_url = "http://192.168.50.238:8080/v1"
api_key = "env:LLM_KEY"
model = "qwen4-35b-a3b"
"#;
    let toml_text = config_with_providers(&format!("{CODEX_PROVIDER}\n{qwen}"));
    let config = load_str(&toml_text, &base_env()).unwrap();
    let provider_debug = format!("{:?}", config.providers["qwen"]);
    assert!(
        !provider_debug.contains("sk-test-12345"),
        "{provider_debug}"
    );
    assert!(provider_debug.contains("Secret(***)"), "{provider_debug}");
}

// 9. A provider no role lists is valid: it loads and stays in the map (the
//    example's commented-out qwen block becomes a fallback only when the user
//    uncomments it and lists it in the roles).
#[test]
fn a_provider_no_role_lists_is_valid() {
    let qwen = r#"[providers.qwen]
kind = "openai"
base_url = "http://192.168.50.238:8080/v1"
model = "qwen4-35b-a3b"
"#;
    let toml_text = config_with_providers(&format!("{CODEX_PROVIDER}\n{qwen}"));
    let config = load_str(&toml_text, &BTreeMap::new()).unwrap();
    assert_eq!(config.providers.len(), 2);
    assert_eq!(config.roles.chat, ["codex"]);
}

// 10. The deploy example loads too, with no ntfy topic in the environment (Discord
//     only for the switch): every role is codex alone and ntfy is off. Its "#> "
//     lines are uncommented and its master key points at a temp file.
#[test]
fn deploy_example_loads_without_ntfy() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("master.key"), "key").unwrap();
    let config = load_str(&deploy_example_for_load(dir.path()), &base_env()).unwrap();
    assert_eq!(config.roles.quick_pass, ["codex"]);
    assert_eq!(config.roles.check, ["codex"]);
    assert_eq!(config.roles.chat, ["codex"]);
    assert_eq!(config.roles.vision, ["codex"]);
    assert_eq!(config.roles.tidy, ["codex"]);
    assert!(
        config.ntfy.is_none(),
        "the commented-out [ntfy] section must not load"
    );
}

// The grader role (the Dreaming sample grader's models).

// 11. The grader role is optional: a config without it loads, and the grader
//     chain is empty (the grader module is then skipped with a reason).
#[test]
fn the_grader_role_is_optional() {
    let toml_text = config_with_providers(CODEX_PROVIDER);
    let config = load_str(&toml_text, &BTreeMap::new()).unwrap();
    assert!(
        config.roles.grader.is_empty(),
        "an unset grader chain is empty: {:?}",
        config.roles.grader
    );
}

// 12. The grader role lists its providers when set.
#[test]
fn the_grader_role_lists_its_providers() {
    let toml_text = config_with_providers(CODEX_PROVIDER).replace(
        "tidy = [\"codex\"]",
        "tidy = [\"codex\"]\ngrader = [\"codex\"]",
    );
    let config = load_str(&toml_text, &BTreeMap::new()).unwrap();
    assert_eq!(config.roles.grader, ["codex"]);
}

// 13. An unknown provider in the grader role fails with the exact path and
//     message, like every other role — and the typed name never comes back.
#[test]
fn an_unknown_provider_in_the_grader_role_names_path_and_index() {
    let toml_text = config_with_providers(CODEX_PROVIDER).replace(
        "tidy = [\"codex\"]",
        "tidy = [\"codex\"]\ngrader = [\"nope\"]",
    );
    let err = load_str(&toml_text, &BTreeMap::new()).unwrap_err();
    assert_eq!(
        err.to_string(),
        "roles.grader[0]: names a provider that is not configured (configured: codex)"
    );
    assert!(!err.to_string().contains("nope"), "{err}");
}

// 13a. The vision role names a configured provider that cannot do vision: the
//      exact path and message, and the typed name is not in the message — the same rule as every other refusal.
#[test]
fn the_vision_role_refuses_a_provider_without_vision() {
    let qwen = r#"[providers.qwen]
kind = "openai"
base_url = "http://192.168.50.238:8080/v1"
model = "qwen4"
"#;
    let toml_text = config_with_providers(&format!("{CODEX_PROVIDER}\n{qwen}"))
        .replace("vision = [\"codex\"]", "vision = [\"qwen\"]");
    let err = load_str(&toml_text, &BTreeMap::new()).unwrap_err();
    assert_eq!(
        err.to_string(),
        "roles.vision[0]: names a provider that cannot do vision"
    );
    assert!(!err.to_string().contains("qwen"), "{err}");
}

// 14. The grader role takes a reasoning budget like the others.
#[test]
fn the_grader_role_takes_a_reasoning_budget() {
    let toml_text = config_with_providers(CODEX_PROVIDER)
        .replace(
            "tidy = [\"codex\"]",
            "tidy = [\"codex\"]\ngrader = [\"codex\"]",
        )
        .replace(
            "[reasoning]",
            "[reasoning.grader]\nmax_output_tokens = 4000\ntimeout_secs = 120\n\n[reasoning]",
        );
    let config = load_str(&toml_text, &BTreeMap::new()).unwrap();
    let budget = config.reasoning["grader"];
    assert_eq!(budget.max_output_tokens, 4000);
    assert_eq!(budget.timeout_secs, 120);
}

// 15. An unknown `[reasoning.<role>]` key names the known ones in the error, and
//     the message is the one `REASONING_ROLES` builds.
#[test]
fn an_unknown_reasoning_role_names_the_known_keys() {
    let toml_text = config_with_providers(CODEX_PROVIDER).replace(
        "[reasoning]",
        "[reasoning.nope]\nmax_output_tokens = 100\ntimeout_secs = 30\n\n[reasoning]",
    );
    let error = load_str(&toml_text, &BTreeMap::new()).unwrap_err();
    assert!(
        error.to_string().contains("reasoning.nope"),
        "the error names the path: {error}"
    );
    assert!(
        error.to_string().contains(
            "unknown role (keys are quick_pass, check, chat, vision, tidy, grader, mentions)"
        ),
        "the message lists the keys: {error}"
    );
}

// 16. Both example configs leave the grader off by default:
//     the line is commented out — it names a model stronger than tidy's, and
//     Codex alone would grade its own work.
#[test]
fn the_examples_leave_the_grader_off_by_default() {
    let example = load_str(EXAMPLE, &base_env()).unwrap();
    assert!(
        example.roles.grader.is_empty(),
        "the example leaves the grader off: {:?}",
        example.roles.grader
    );
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("master.key"), "key").unwrap();
    let deploy = load_str(&deploy_example_for_load(dir.path()), &base_env()).unwrap();
    assert!(
        deploy.roles.grader.is_empty(),
        "the deploy example leaves the grader off: {:?}",
        deploy.roles.grader
    );
}

// 11. `[api] listen` is read; no section means no API server.
#[test]
fn api_section_is_read_and_optional() {
    let config = load_str(EXAMPLE, &base_env()).unwrap();
    assert!(config.api.is_none());
    let text = format!("{EXAMPLE}\n[api]\nlisten = \"127.0.0.1:8790\"\n");
    let config = load_str(&text, &base_env()).unwrap();
    assert_eq!(
        config.api.unwrap().listen,
        "127.0.0.1:8790".parse::<std::net::SocketAddr>().unwrap()
    );
}

// 12. A listen address that is not `ip:port` is refused, naming `api.listen`.
#[test]
fn api_listen_that_is_not_an_address_names_the_path() {
    let text = format!("{EXAMPLE}\n[api]\nlisten = \"nope\"\n");
    let err = load_str(&text, &base_env()).unwrap_err();
    assert!(err.to_string().contains("api.listen"), "{err}");
}

// 13. `LETOPIS_API_LISTEN` overrides an existing key.
#[test]
fn env_overrides_api_listen() {
    let text = format!("{EXAMPLE}\n[api]\nlisten = \"127.0.0.1:8790\"\n");
    let mut env = base_env();
    env.insert(
        "LETOPIS_API_LISTEN".to_string(),
        "127.0.0.1:9999".to_string(),
    );
    let config = load_str(&text, &env).unwrap();
    assert_eq!(config.api.unwrap().listen.port(), 9999);
}

// 13b. `[web] listen` is read; no section means no web server.
#[test]
fn web_section_is_read_and_optional() {
    let config = load_str(EXAMPLE, &base_env()).unwrap();
    assert!(config.web.is_none());
    let text = format!("{EXAMPLE}\n[web]\nlisten = \"127.0.0.1:8791\"\n");
    let config = load_str(&text, &base_env()).unwrap();
    assert_eq!(
        config.web.unwrap().listen,
        "127.0.0.1:8791".parse::<std::net::SocketAddr>().unwrap()
    );
}

// 13c. A web listen address that is not `ip:port` is refused, naming `web.listen`.
#[test]
fn web_listen_that_is_not_an_address_names_the_path() {
    let text = format!("{EXAMPLE}\n[web]\nlisten = \"nope\"\n");
    let err = load_str(&text, &base_env()).unwrap_err();
    assert!(err.to_string().contains("web.listen"), "{err}");
}

// 13d. `LETOPIS_WEB_LISTEN` overrides an existing key, like `LETOPIS_API_LISTEN`.
#[test]
fn env_overrides_web_listen() {
    let text = format!("{EXAMPLE}\n[web]\nlisten = \"127.0.0.1:8791\"\n");
    let mut env = base_env();
    env.insert(
        "LETOPIS_WEB_LISTEN".to_string(),
        "127.0.0.1:9999".to_string(),
    );
    let config = load_str(&text, &env).unwrap();
    assert_eq!(config.web.unwrap().listen.port(), 9999);
}

// 13e. An unknown key in `[web]` is refused (`deny_unknown_fields`).
#[test]
fn unknown_key_in_web_is_refused() {
    let text = format!("{EXAMPLE}\n[web]\nlisten = \"127.0.0.1:8791\"\nbogus = 1\n");
    let err = load_str(&text, &base_env()).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("web"), "{err}");
    assert!(message.contains("bogus"), "{err}");
}

// 14. `[api] recall_floor` defaults to 0.55, is read when set, and must be within 0.0-1.0.
#[test]
fn api_recall_floor_defaults_reads_and_validates() {
    let text = format!("{EXAMPLE}\n[api]\nlisten = \"127.0.0.1:8790\"\n");
    assert_eq!(
        load_str(&text, &base_env())
            .unwrap()
            .api
            .unwrap()
            .recall_floor,
        0.55
    );
    let text = format!("{EXAMPLE}\n[api]\nlisten = \"127.0.0.1:8790\"\nrecall_floor = 0.6\n");
    assert_eq!(
        load_str(&text, &base_env())
            .unwrap()
            .api
            .unwrap()
            .recall_floor,
        0.6
    );
    let text = format!("{EXAMPLE}\n[api]\nlisten = \"127.0.0.1:8790\"\nrecall_floor = 1.5\n");
    let err = load_str(&text, &base_env()).unwrap_err();
    assert!(err.to_string().contains("api.recall_floor"), "{err}");
}

// 15. `[api] session_idle_minutes` defaults to 15, is read when set, and must be 1-720.
#[test]
fn api_session_idle_minutes_defaults_reads_and_validates() {
    let idle = |extra: &str| {
        let text = format!("{EXAMPLE}\n[api]\nlisten = \"127.0.0.1:8790\"\n{extra}");
        load_str(&text, &base_env()).map(|c| c.api.unwrap().session_idle_minutes)
    };
    assert_eq!(idle("").unwrap(), 15);
    assert_eq!(idle("session_idle_minutes = 30\n").unwrap(), 30);
    assert_eq!(idle("session_idle_minutes = 720\n").unwrap(), 720);
    for bad in ["0", "721"] {
        let err = idle(&format!("session_idle_minutes = {bad}\n")).unwrap_err();
        assert!(
            err.to_string().contains("api.session_idle_minutes"),
            "{err}"
        );
    }
}

// 16. `[api] allowed_hosts` is absent by default, read when set, and must be a non-empty
// list of non-empty names.
#[test]
fn api_allowed_hosts_defaults_reads_and_validates() {
    let hosts = |extra: &str| {
        let text = format!("{EXAMPLE}\n[api]\nlisten = \"127.0.0.1:8790\"\n{extra}");
        load_str(&text, &base_env()).map(|c| c.api.unwrap().allowed_hosts)
    };
    assert_eq!(hosts("").unwrap(), None);
    assert_eq!(
        hosts("allowed_hosts = [\"letopis.lan\", \"127.0.0.1:8790\"]\n").unwrap(),
        Some(vec![
            "letopis.lan".to_string(),
            "127.0.0.1:8790".to_string()
        ])
    );
    for bad in ["[]", "[\"\"]"] {
        let err = hosts(&format!("allowed_hosts = {bad}\n")).unwrap_err();
        assert!(err.to_string().contains("api.allowed_hosts"), "{err}");
    }
}

// A wrongly typed value never appears in the error text: the path and the
// expected type only.
#[test]
fn a_wrongly_typed_value_is_not_echoed_in_the_error() {
    let text = format!(
        "{}\n[dreaming]\nenabled = true\nquiet_start = \"01:00\"\nquiet_end = \"06:00\"\nmax_model_calls = \"sk-live-TOKENVALUE-9\"\nmax_minutes = 60\n",
        config_with_providers(CODEX_PROVIDER)
    );
    let err = load_str(&text, &BTreeMap::new()).unwrap_err().to_string();
    assert!(!err.contains("TOKENVALUE"), "{err}");
    assert!(err.contains("dreaming"), "{err}");
    assert!(err.contains("expected"), "{err}");
}

// A value that itself contains ", expected " is not echoed either, and a bad time names only
// the path and the format.
#[test]
fn error_text_never_holds_a_value_even_one_that_mimics_the_format() {
    let text = format!(
        "{}\n[dreaming]\nenabled = true\nquiet_start = \"01:00\"\nquiet_end = \"06:00\"\nmax_model_calls = \"sk-A, expected u32\"\nmax_minutes = 60\n",
        config_with_providers(CODEX_PROVIDER)
    );
    let err = load_str(&text, &BTreeMap::new()).unwrap_err().to_string();
    assert!(!err.contains("sk-A"), "{err}");
    let bad_time = config_with_providers(CODEX_PROVIDER).replace("08:30", "sk-SECRET-time");
    let err = load_str(&bad_time, &BTreeMap::new())
        .unwrap_err()
        .to_string();
    assert!(!err.contains("SECRET"), "{err}");
    assert!(
        err.contains("schedule.morning") && err.contains("expected HH:MM"),
        "{err}"
    );
}

// 17. The flat sections the env table gained: pricing, budget, answer, search,
// attention — every key takes its `LETOPIS_*` override. A Float key takes a finite
// float (`nan` and `inf` are ignored); an Integer key takes an `i64`, else a finite
// float that load refuses with the normal type error and never shows the value; a
// section name that is only a prefix of another word is ignored.
#[test]
fn env_overrides_pricing_budget_answer_search_attention() {
    let text = format!(
        "{}\n[pricing]\nlitellm = true\n[budget]\nbackground_reserve = 0.2\nmonthly_usd = 50\n[answer]\ncontext_tokens = 4000\n[attention]\ndaily_total = 8\n[search]\nbackend = \"provider\"\ntimeout_secs = 60\n",
        config_with_providers(CODEX_PROVIDER)
    );
    let mut env = BTreeMap::new();
    env.insert("LETOPIS_PRICING_LITELLM".to_string(), "false".to_string());
    env.insert(
        "LETOPIS_BUDGET_BACKGROUND_RESERVE".to_string(),
        "0.4".to_string(),
    );
    env.insert("LETOPIS_BUDGET_MONTHLY_USD".to_string(), "12.5".to_string());
    env.insert(
        "LETOPIS_ANSWER_CONTEXT_TOKENS".to_string(),
        "8000".to_string(),
    );
    env.insert("LETOPIS_ATTENTION_DAILY_TOTAL".to_string(), "9".to_string());
    env.insert("LETOPIS_SEARCH_TIMEOUT_SECS".to_string(), "30".to_string());
    let config = load_str(&text, &env).unwrap();
    assert!(
        !config.pricing.litellm,
        "pricing.litellm takes the override"
    );
    assert_eq!(config.budget.background_reserve, 0.4);
    assert_eq!(config.budget.monthly_usd, 12.5);
    assert_eq!(config.answer.context_tokens, 8000);
    assert_eq!(config.attention.daily_total, 9);
    let SearchBackend::Provider { timeout_secs, .. } = config.search.unwrap() else {
        panic!("the provider backend stands");
    };
    assert_eq!(timeout_secs, 30, "search.timeout_secs takes the override");

    // `nan` on the Integer key is ignored: the file's 50 stands.
    let mut nan = BTreeMap::new();
    nan.insert("LETOPIS_BUDGET_MONTHLY_USD".to_string(), "nan".to_string());
    let config = load_str(&text, &nan).unwrap();
    assert_eq!(config.budget.monthly_usd, 50.0, "nan is ignored");
    // `inf` on the Float key is ignored too.
    let mut inf = BTreeMap::new();
    inf.insert(
        "LETOPIS_BUDGET_BACKGROUND_RESERVE".to_string(),
        "inf".to_string(),
    );
    let config = load_str(&text, &inf).unwrap();
    assert_eq!(config.budget.background_reserve, 0.2, "inf is ignored");
    // An Integer key given `12.5`: load refuses it, naming the path, never the value.
    let mut half = BTreeMap::new();
    half.insert(
        "LETOPIS_ATTENTION_DAILY_TOTAL".to_string(),
        "12.5".to_string(),
    );
    let err = load_str(&text, &half).unwrap_err().to_string();
    assert!(!err.contains("12.5"), "the value is never shown: {err}");
    assert!(err.contains("attention"), "{err}");
    // A section name that is only a prefix of another word: ignored, the file stands.
    let mut prefix = BTreeMap::new();
    prefix.insert("LETOPIS_SEARCHX_TIMEOUT_SECS".to_string(), "30".to_string());
    let config = load_str(&text, &prefix).unwrap();
    let SearchBackend::Provider { timeout_secs, .. } = config.search.unwrap() else {
        panic!("the provider backend stands");
    };
    assert_eq!(timeout_secs, 60, "LETOPIS_SEARCHX_… is ignored");
}

// 18. A refused value is never shown (an env value may be a secret typed into
// the wrong key): every overridable string key that validation can refuse takes a
// distinctive bad value from the env, and the error names the path and what is allowed —
// never the value. Each case carries its own needle: the part of the value a leak would
// show (for a `secret:` reference, the name after the prefix).
#[test]
fn a_refused_env_value_is_never_shown() {
    let base = config_with_providers(CODEX_PROVIDER);
    let refused = |extra: &str, var: &str, value: &str, needle: &str, path: &str| {
        let text = format!("{base}\n{extra}");
        let mut env = BTreeMap::new();
        env.insert(var.to_string(), value.to_string());
        let err = load_str(&text, &env).unwrap_err().to_string();
        assert!(err.contains(path), "{err}");
        assert!(!err.contains(needle), "{err}");
    };
    refused(
        "",
        "LETOPIS_GENERAL_TIME_ZONE",
        "Zulu/9",
        "Zulu/9",
        "general.time_zone",
    );
    refused(
        "[api]\nlisten = \"127.0.0.1:8790\"\n",
        "LETOPIS_API_LISTEN",
        "not-an-address-42",
        "not-an-address-42",
        "api.listen",
    );
    refused(
        "[api]\nlisten = \"127.0.0.1:8790\"\nrecall_floor = 0.55\nsession_idle_minutes = 15\n",
        "LETOPIS_API_RECALL_FLOOR",
        "7.25",
        "7.25",
        "api.recall_floor",
    );
    refused(
        "[api]\nlisten = \"127.0.0.1:8790\"\nrecall_floor = 0.55\nsession_idle_minutes = 15\n",
        "LETOPIS_API_SESSION_IDLE_MINUTES",
        "9999",
        "9999",
        "api.session_idle_minutes",
    );
    refused(
        "[web]\nlisten = \"127.0.0.1:8791\"\n",
        "LETOPIS_WEB_LISTEN",
        "x:y:z:9",
        "x:y:z:9",
        "web.listen",
    );
    refused(
        "",
        "LETOPIS_SCHEDULE_MORNING",
        "25:99",
        "25:99",
        "schedule.morning",
    );
    refused(
        "[dreaming]\nquiet_start = \"01:00\"\nquiet_end = \"06:00\"\n",
        "LETOPIS_DREAMING_QUIET_START",
        "4:5:6:7",
        "4:5:6:7",
        "dreaming.quiet_start",
    );
    refused(
        "[pricing]\nlitellm_url = \"http://127.0.0.1:9/price-list\"\n",
        "LETOPIS_PRICING_LITELLM_URL",
        "gopher://unique-7",
        "gopher://unique-7",
        "pricing.litellm_url",
    );
    refused(
        "[search]\nbackend = \"provider\"\n",
        "LETOPIS_SEARCH_BACKEND",
        "google",
        "google",
        "search.backend",
    );
    refused(
        "[search]\nbackend = \"api\"\napi = \"searxng\"\nbase_url = \"http://127.0.0.1:9/s\"\n",
        "LETOPIS_SEARCH_API",
        "bravo",
        "bravo",
        "search.api",
    );
    refused(
        "",
        "LETOPIS_DISCORD_TOKEN",
        "secret:Not A Name",
        "Not A Name",
        "discord.token",
    );
}

// 18b. A refused `channels.home` entry is never shown: the error names the
// path and the configured platforms, never the entry itself.
#[test]
fn a_refused_channels_entry_is_never_shown() {
    let text = format!(
        "{}\n[channels]\nhome = [\"myspace-7\"]\n",
        config_with_providers(CODEX_PROVIDER)
    );
    let err = load_str(&text, &BTreeMap::new()).unwrap_err().to_string();
    assert!(err.contains("channels.home"), "{err}");
    assert!(!err.contains("myspace-7"), "{err}");
}
