# The web UI

The web UI is your own window into Letopis: everything it has stored, what needs a decision, a
chat, and the settings. It has one account, yours.

![The home page, with invented data](images/home.png)

## Turning it on

1. Uncomment the two `[web]` lines in your configuration file and restart the hub.
2. Create the login once:

   ```sh
   docker compose -f deploy/compose.yml exec hub letopis web init
   ```

   It asks for a password of at least 12 characters and prints a key for your authenticator app and
   eight recovery codes. They are shown **once**: store them now.
3. Put HTTPS in front of it (below) and sign in with the password and the current code.

## The pages

| Page | What you do there |
|---|---|
| **Home** | See what needs you, what is due today and the last changes |
| **Chat** | Talk to Letopis as on Discord, with files and hold-to-talk |
| **Inbox** | Answer proposals and other questions waiting for you |
| **Items** | Search and filter everything filed; open, edit or close an item |
| **Pages** | Read the pages written about you, people and recurring questions |
| **History** | Look through what the collector and imports saved |
| **Log** | See every change and undo it |
| **Settings** | Settings, API clients, the collector, secrets, plugins, AI services and tasks, spending |

On a phone the main places are in a bar at the bottom, and the rest under **More**.

## Sensitive items

Items about health, money or identity are hidden by default. The button at the top right switches
between **Sensitive hidden** and **Sensitive shown**, for this session only.

## Confirming it is you

Some actions ask for a fresh code from your authenticator, such as trusting an AI service, adding an
API client, approving a plugin, restarting, or undoing a whole run. A recovery code cannot be used
for this.

Five failed sign-ins lock the login for 15 minutes. You stay signed in for up to 30 days, or until
12 hours pass without use.

## Commands on the server

| Command | What it does |
|---|---|
| `letopis web init` | Creates the login |
| `letopis web reset` | Replaces password, authenticator key and recovery codes, and signs out everywhere |
| `letopis web sessions` | Lists who is signed in |
| `letopis web revoke --all` | Signs out everywhere |

## HTTPS through a reverse proxy

The login cookie only works over HTTPS. Any reverse proxy that terminates TLS will do; how you name
the host and get its certificate is your choice. This nginx block routes the web UI and the few API
paths that helpers on other machines need, and hides the rest:

```nginx
server {
    listen 80;
    listen 443 ssl;
    http2 on;
    server_name letopis.example.com;
    ssl_certificate     /path/to/fullchain.pem;
    ssl_certificate_key /path/to/privkey.pem;
    if ($scheme = http) { return 301 https://$host$request_uri; }

    resolver 127.0.0.11 valid=30s ipv6=off;
    set $letopis_api http://hub:8790;
    set $letopis_web http://hub:8791;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_read_timeout 120s;

    location = /v1/health           { proxy_pass $letopis_api; }
    location = /v1/collect          { client_max_body_size 2m; proxy_pass $letopis_api; }
    location = /v1/collect/settings { proxy_pass $letopis_api; }
    location /v1/voice              { client_max_body_size 13m; proxy_pass $letopis_api; }
    location /v1/                   { default_type text/plain; return 404 "not found\n"; }
    location = /mcp                 { default_type text/plain; return 404 "not found\n"; }
    location /                      { client_max_body_size 13m; proxy_pass $letopis_web; }
}
```

- If nginx runs in its own container, join it to the `letopis-rs_default` network. If it runs on the
  host, use `127.0.0.1:8790` and `127.0.0.1:8791` and drop the `resolver` line.
- Pass the original `Host` header through, and do not override `Referrer-Policy`; otherwise every
  form is refused.
- Do not cache: pages belong to your session.

## As a desktop app

Any Chromium-based browser can open it in its own window:

```sh
chromium --app=https://letopis.example.com
```

For a key that records your voice from anywhere, see [Desktop push-to-talk](using/desk.md).
