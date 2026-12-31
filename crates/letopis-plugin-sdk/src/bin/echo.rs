//! The test plugin: echoes tool arguments, captures once per `capture` job run, greets (`hello` also captures and writes its pid).
//! Its manifest is `echo/plugin.toml`. It writes only through the SDK.

use std::process::ExitCode;

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_plugin_sdk::protocol::{InitializeParams, LogLevel};
use letopis_plugin_sdk::{HostHandle, Info, Plugin, PluginError, serve_stdio};
use serde_json::{Map, Value};

struct Echo {
    host: Option<HostHandle>,
    /// What `initialize` handed over, for the `init` tool.
    init: Value,
}

#[async_trait]
impl Plugin for Echo {
    async fn initialize(
        &mut self,
        init: InitializeParams,
        host: HostHandle,
    ) -> Result<Info, PluginError> {
        host.log(LogLevel::Info, "echo plugin ready");
        self.init = serde_json::json!({
            "config": init.config,
            "secrets": init.secrets,
            "data_dir": init.data_dir,
            "time_zone": init.time_zone,
        });
        self.host = Some(host);
        Ok(Info {
            name: init.plugin,
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    async fn run_job(&self, job: &str, now: Timestamp) -> Result<String, PluginError> {
        if job == "capture" {
            let host = self
                .host
                .as_ref()
                .ok_or_else(|| PluginError::failure("not initialized"))?;
            host.capture("echo-capture", "echo captured something", Some(now))
                .await?;
        }
        Ok(format!("ran {job}"))
    }

    async fn call_tool(&self, tool: &str, args: Map<String, Value>) -> Result<String, PluginError> {
        match tool {
            "say" => Ok(Value::Object(args).to_string()),
            "slow" => {
                let ms = args.get("ms").and_then(Value::as_u64).unwrap_or(0);
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                Ok(format!("slept {ms}"))
            }
            // The names of the environment variables the host gave this process, sorted: the
            // host tests use it to prove the environment was cleared.
            "env" => {
                let mut names: Vec<String> = std::env::vars_os()
                    .map(|(k, _)| k.to_string_lossy().into_owned())
                    .collect();
                names.sort();
                Ok(names.join(","))
            }
            // What `initialize` handed over: config, secrets, data dir and time zone.
            "init" => Ok(self.init.to_string()),
            "pid" => Ok(std::process::id().to_string()),
            // Asks the host to notify the user with `text`; the host's answer is the text.
            "notify" => {
                let host = self
                    .host
                    .as_ref()
                    .ok_or_else(|| PluginError::failure("not initialized"))?;
                let text = args.get("text").and_then(Value::as_str).unwrap_or("hi");
                host.notify(text).await?;
                Ok("notified".into())
            }
            // Closes stdout but keeps running, as a broken plugin might: the process turns
            // into a shell that closes fd 1 and sleeps (no `unsafe` needed).
            "close_stdout" => {
                use std::os::unix::process::CommandExt;
                #[allow(
                    clippy::disallowed_methods,
                    reason = "the test plugin turns itself into a silent sleeper; argv only, no input from the host"
                )]
                let mut sleeper = std::process::Command::new("sh");
                let error = sleeper.args(["-c", "exec 1>&-; exec sleep 300"]).exec();
                Err(PluginError::failure(format!("cannot exec: {error}")))
            }
            // Dies at once, as a crashing plugin would: the host test for restarts.
            "crash" => std::process::exit(3),
            other => Err(PluginError::failure(format!("unknown tool `{other}`"))),
        }
    }

    async fn run_command(&self, command: &str, args: Vec<String>) -> Result<String, PluginError> {
        match command {
            // Adds one capture, writes its pid to `<data_dir>/pid` (the host test checks the
            // process is gone afterwards) and greets.
            "hello" => {
                let host = self
                    .host
                    .as_ref()
                    .ok_or_else(|| PluginError::failure("not initialized"))?;
                host.capture("hello", "hello", None).await?;
                // Only when the host made the directory (a bare test host may not have).
                let dir = self.init.get("data_dir").and_then(Value::as_str);
                if let Some(dir) = dir.filter(|d| std::path::Path::new(d).is_dir()) {
                    std::fs::write(
                        std::path::Path::new(dir).join("pid"),
                        std::process::id().to_string(),
                    )
                    .map_err(|e| PluginError::failure(format!("cannot write the pid: {e}")))?;
                }
                Ok(format!("hello {}", args.join(" ")))
            }
            other => Err(PluginError::failure(format!("unknown command `{other}`"))),
        }
    }
}

fn main() -> ExitCode {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return ExitCode::FAILURE;
    };
    let result = rt.block_on(serve_stdio(Echo {
        host: None,
        init: Value::Null,
    }));
    // Stdin is read on a blocking thread; do not wait for it.
    rt.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
