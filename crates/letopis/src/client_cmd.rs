//! `letopis client`: add, list and revoke API clients, and change their scopes and trust.

use clap::Subcommand;
use letopis_core::api_client::{Scope, default_scopes};
use letopis_core::ports::{ApiClientRepo, Clock};
use letopis_hub::Hub;
use letopis_hub::clients::{self, ClientSummary};
use std::collections::BTreeSet;

/// What `letopis client` can do.
#[derive(Debug, Subcommand)]
pub enum ClientAction {
    /// Add a client and print its token once.
    Add {
        /// The client's name: 1-40 characters of a-z, 0-9 and -.
        name: String,
        /// Let this client see `Sensitive` items. Change it later with `client trust` or
        /// `client untrust`.
        #[arg(long)]
        trusted: bool,
        /// What the client may call: read, write, collect, voice or plugin:<name>;
        /// repeat for several. Without any: read and write.
        #[arg(long = "scope", value_name = "SCOPE")]
        scope: Vec<Scope>,
    },
    /// List every client: name, trusted, created, revoked, last call, scopes.
    List,
    /// Revoke a client: its token stops working.
    Revoke {
        /// The client's name.
        name: String,
    },
    /// Show a client's scopes, or add and remove some.
    Scopes {
        /// The client's name.
        name: String,
        /// A scope to add; repeat for several.
        #[arg(long = "add", value_name = "SCOPE")]
        add: Vec<Scope>,
        /// A scope to remove; repeat for several.
        #[arg(long = "remove", value_name = "SCOPE")]
        remove: Vec<Scope>,
    },
    /// Let a client be shown `Sensitive` items. Needs `--yes`; nothing is written without it.
    Trust {
        /// The client's name.
        name: String,
        /// Confirm.
        #[arg(long)]
        yes: bool,
    },
    /// Stop showing a client `Sensitive` items.
    Untrust {
        /// The client's name.
        name: String,
    },
}

#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
/// Runs one `client` action against the hub's store.
pub async fn run(hub: &Hub, action: ClientAction) -> anyhow::Result<()> {
    print!(
        "{}",
        execute(&hub.store, hub.deps.clock.as_ref(), action).await?
    );
    Ok(())
}

/// Runs one action and returns what to print.
async fn execute(
    store: &dyn ApiClientRepo,
    clock: &dyn Clock,
    action: ClientAction,
) -> anyhow::Result<String> {
    Ok(match action {
        ClientAction::Add {
            name,
            trusted,
            scope,
        } => {
            let scopes: BTreeSet<Scope> = if scope.is_empty() {
                default_scopes()
            } else {
                scope.into_iter().collect()
            };
            let token = clients::add_client(store, clock, &name, trusted, &scopes).await?;
            add_text(&name, &token)
        }
        ClientAction::List => list_text(&clients::list_clients(store).await?),
        ClientAction::Revoke { name } => {
            format!(
                "{}\n",
                revoke_text(&name, clients::revoke_client(store, clock, &name).await?)
            )
        }
        ClientAction::Scopes { name, add, remove } => {
            let scopes = if add.is_empty() && remove.is_empty() {
                clients::scopes_of(store, &name).await?
            } else {
                clients::change_scopes(store, &name, &add, &remove).await?
            };
            format!("{name}\tscopes={}\n", clients::join(&scopes))
        }
        ClientAction::Trust { name, yes } => {
            if yes {
                let changed = clients::set_trusted(store, &name, true).await?;
                trust_text(&name, changed)
            } else {
                // A typo says so even without `--yes`: the warning is only for a
                // client that exists.
                clients::find_live(store, &name).await?;
                format!(
                    "{name} may then receive sensitive personal data. Re-run with --yes to confirm.\n"
                )
            }
        }
        ClientAction::Untrust { name } => {
            let changed = clients::set_trusted(store, &name, false).await?;
            untrust_text(&name, changed)
        }
    })
}

/// The `client trust --yes` output: what changed, or that it already was.
fn trust_text(name: &str, changed: bool) -> String {
    if changed {
        format!("{name} is now trusted\n")
    } else {
        format!("{name} is already trusted\n")
    }
}

/// The `client untrust` output: what changed, or that it already was not.
fn untrust_text(name: &str, changed: bool) -> String {
    if changed {
        format!("{name} is no longer trusted\n")
    } else {
        format!("{name} is already not trusted\n")
    }
}

/// The `client add` output: the token, then the one-time warning.
fn add_text(name: &str, token: &str) -> String {
    format!("client {name} added\n{token}\nstore it now: it is not shown again\n")
}

/// The `client revoke` output.
fn revoke_text(name: &str, revoked: bool) -> String {
    if revoked {
        format!("revoked {name}")
    } else {
        format!("nothing revoked: no live client named {name}")
    }
}

/// The `client list` output: one line per client, or a note when there are none.
fn list_text(list: &[ClientSummary]) -> String {
    if list.is_empty() {
        return "no clients\n".to_string();
    }
    let when = |t: Option<String>| t.unwrap_or_else(|| "-".to_string());
    list.iter()
        .map(|s| {
            format!(
                "{}\ttrusted={}\tcreated={}\trevoked={}\tlast call={}\tscopes={}\n",
                s.client.name,
                s.client.trusted,
                s.client.created_at,
                when(s.client.revoked_at.map(|t| t.to_string())),
                when(s.last_call.map(|t| t.to_string())),
                clients::join(&s.client.scopes),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::api_client::ApiClient;
    use letopis_core::ids::ApiClientId;

    #[test]
    fn add_prints_the_token_and_the_warning() {
        let text = add_text("hermes", "lt_abc");
        assert!(text.contains("lt_abc"));
        assert!(text.contains("store it now: it is not shown again"));
    }

    #[test]
    fn list_shows_each_client_and_says_so_when_empty() {
        assert_eq!(list_text(&[]), "no clients\n");
        let summary = ClientSummary {
            client: ApiClient {
                id: ApiClientId::new(),
                name: "hermes".into(),
                trusted: true,
                scopes: letopis_core::api_client::default_scopes(),
                created_at: "2026-12-19T10:00:00Z".parse().unwrap(),
                revoked_at: None,
            },
            last_call: None,
        };
        assert_eq!(
            list_text(&[summary]),
            "hermes\ttrusted=true\tcreated=2026-12-19T10:00:00Z\trevoked=-\tlast call=-\tscopes=read,write\n"
        );
    }

    #[test]
    fn revoke_reports_whether_a_client_was_live() {
        assert_eq!(revoke_text("hermes", true), "revoked hermes");
        assert!(revoke_text("hermes", false).starts_with("nothing revoked"));
    }

    use jiff::tz::TimeZone;
    use letopis_core::api_client::token_hash;
    use letopis_hub::clock::SimClock;
    use letopis_memory::MemoryStore;

    fn scope(s: &str) -> Scope {
        s.parse().unwrap()
    }

    async fn run_action(store: &MemoryStore, action: ClientAction) -> anyhow::Result<String> {
        let clock = SimClock::at(TimeZone::UTC, "2026-12-19T10:00:00Z".parse().unwrap());
        execute(store, &clock, action).await
    }

    fn add(name: &str, scopes: &[&str]) -> ClientAction {
        ClientAction::Add {
            name: name.into(),
            trusted: false,
            scope: scopes.iter().map(|s| scope(s)).collect(),
        }
    }

    async fn scopes_of(store: &MemoryStore, name: &str) -> String {
        clients::join(&clients::scopes_of(store, name).await.unwrap())
    }

    #[tokio::test]
    async fn add_stores_the_given_scopes_or_read_and_write() {
        let store = MemoryStore::new();
        run_action(&store, add("x", &["read"])).await.unwrap();
        run_action(&store, add("y", &[])).await.unwrap();
        run_action(&store, add("z", &["write", "plugin:finance", "write"]))
            .await
            .unwrap();
        assert_eq!(scopes_of(&store, "x").await, "read");
        assert_eq!(scopes_of(&store, "y").await, "read,write");
        assert_eq!(scopes_of(&store, "z").await, "plugin:finance,write");
        let token = run_action(&store, add("w", &[])).await.unwrap();
        let token = token.lines().nth(1).unwrap();
        assert!(
            store
                .api_client_by_token(&token_hash(token))
                .await
                .unwrap()
                .is_some()
        );
    }

    /// `client add --scope voice` parses through clap and the
    /// action stores the `voice` scope.
    #[tokio::test]
    async fn client_add_accepts_the_voice_scope() {
        use clap::Parser;

        #[derive(Debug, Parser)]
        struct Wrap {
            #[command(subcommand)]
            action: ClientAction,
        }

        let parsed = Wrap::try_parse_from(["client", "add", "n", "--scope", "voice"])
            .unwrap()
            .action;
        let scope = match parsed {
            ClientAction::Add { scope, .. } => scope,
            _ => unreachable!("add parses to Add"),
        };
        assert_eq!(scope, vec![Scope::Voice]);

        let store = MemoryStore::new();
        run_action(&store, add("n", &["voice"])).await.unwrap();
        assert_eq!(scopes_of(&store, "n").await, "voice");
    }

    #[tokio::test]
    async fn scopes_add_remove_show_and_refuse_an_empty_result() {
        let store = MemoryStore::new();
        run_action(&store, add("x", &["read"])).await.unwrap();
        let change = |add: &[&str], remove: &[&str]| ClientAction::Scopes {
            name: "x".into(),
            add: add.iter().map(|s| scope(s)).collect(),
            remove: remove.iter().map(|s| scope(s)).collect(),
        };
        let out = run_action(&store, change(&["collect"], &[])).await.unwrap();
        assert_eq!(out, "x\tscopes=collect,read\n");
        let out = run_action(&store, change(&["write"], &["read"]))
            .await
            .unwrap();
        assert_eq!(out, "x\tscopes=collect,write\n");
        assert_eq!(
            run_action(&store, change(&[], &[])).await.unwrap(),
            "x\tscopes=collect,write\n"
        );
        assert!(
            run_action(&store, change(&[], &["collect", "write"]))
                .await
                .is_err()
        );
        assert_eq!(scopes_of(&store, "x").await, "collect,write");
        let nobody = ClientAction::Scopes {
            name: "nobody".into(),
            add: vec![scope("read")],
            remove: vec![],
        };
        assert!(run_action(&store, nobody).await.is_err());
        run_action(&store, ClientAction::Revoke { name: "x".into() })
            .await
            .unwrap();
        assert!(run_action(&store, change(&["read"], &[])).await.is_err());
    }

    #[tokio::test]
    async fn trust_needs_yes_and_untrust_reverses_it() {
        let store = MemoryStore::new();
        run_action(&store, add("x", &[])).await.unwrap();
        async fn trusted(store: &MemoryStore) -> bool {
            store.api_clients().await.unwrap()[0].trusted
        }
        let trust = |yes| ClientAction::Trust {
            name: "x".into(),
            yes,
        };
        let out = run_action(&store, trust(false)).await.unwrap();
        assert!(out.contains("Re-run with --yes to confirm."), "{out}");
        assert!(!trusted(&store).await);
        run_action(&store, trust(true)).await.unwrap();
        assert!(trusted(&store).await);
        run_action(&store, ClientAction::Untrust { name: "x".into() })
            .await
            .unwrap();
        assert!(!trusted(&store).await);
        let nobody = ClientAction::Untrust {
            name: "nobody".into(),
        };
        assert!(run_action(&store, nobody).await.is_err());
    }

    /// a typo says `client: no live client named …` even
    /// without `--yes` — the warning is only for a client that exists.
    #[tokio::test]
    async fn trust_with_a_typo_says_no_live_client_even_without_yes() {
        let store = MemoryStore::new();
        let err = run_action(
            &store,
            ClientAction::Trust {
                name: "typo".into(),
                yes: false,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), "client: no live client named typo");
    }

    /// The second `--yes` trust says it was already trusted.
    #[tokio::test]
    async fn trust_yes_twice_says_already_trusted() {
        let store = MemoryStore::new();
        run_action(&store, add("x", &[])).await.unwrap();
        let trust = || ClientAction::Trust {
            name: "x".into(),
            yes: true,
        };
        assert_eq!(
            run_action(&store, trust()).await.unwrap(),
            "x is now trusted\n"
        );
        assert_eq!(
            run_action(&store, trust()).await.unwrap(),
            "x is already trusted\n"
        );
    }

    /// The second untrust says it was already not trusted.
    #[tokio::test]
    async fn untrust_twice_says_already_not_trusted() {
        let store = MemoryStore::new();
        run_action(&store, add("x", &[])).await.unwrap();
        let untrust = || ClientAction::Untrust { name: "x".into() };
        assert_eq!(
            run_action(&store, untrust()).await.unwrap(),
            "x is already not trusted\n"
        );
        run_action(
            &store,
            ClientAction::Trust {
                name: "x".into(),
                yes: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            run_action(&store, untrust()).await.unwrap(),
            "x is no longer trusted\n"
        );
        assert_eq!(
            run_action(&store, untrust()).await.unwrap(),
            "x is already not trusted\n"
        );
    }
}
