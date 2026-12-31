# Models and providers

Letopis runs no models itself. A **provider** is a model service you name in `[providers.<name>]`;
a **role** is a job, with an ordered list of providers to try.

## Kinds

- `kind = "codex"`: the Codex CLI on a subscription. Needs the CLI signed in (the Docker image
  includes it).
- `kind = "openai"`: any OpenAI-compatible HTTP API, local or hosted.

```toml
[providers.local]
kind = "openai"
base_url = "http://192.168.1.10:8080/v1"
api_key = "file:/run/secrets/llm-key"
model = "your-model"
local = true          # free and private; also trusted unless trusted = false
reasoning = "qwen"    # "qwen", "openrouter" or "none"
vision = true
timeout_secs = 180
```

## Roles

```toml
[roles]
quick_pass = ["codex", "local"]   # files a message
check      = ["codex"]            # verifies filings
chat       = ["codex"]            # answers
vision     = ["codex"]            # describes images
tidy       = ["codex"]            # the nightly run
# grader   = ["strong-model"]     # grades a few outputs a night (optional)
# rerank   = ["local"]            # reranks search hits (optional)
```

The first provider that answers wins; the next is the fallback. A provider that keeps failing is
left alone for a while.

## Sensitive data

A sensitive request goes only to **trusted** providers. `local = true` providers are trusted by
default, so set it only for machines that are really yours. Trust others with
`letopis trust <name> --yes`; see [Privacy and security](../help/privacy.md).

## Cost

Every call is priced from a public price list (or your `[pricing.manual]` numbers) and reported on
the web **Usage** page. `[budget]` warns at 80% of `monthly_usd`; with `hard_cap = true` cloud calls
are refused past it, while local models keep answering.

## Reasoning limits

`[reasoning.<role>]` sets `max_output_tokens` and `timeout_secs` for a role that uses reasoning.
