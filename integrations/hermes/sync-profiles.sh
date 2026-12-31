#!/usr/bin/env bash
# Gives every Hermes profile the Letopis memory provider: the plugin folder, the provider
# selection, and a token of its own. Safe to run again: a run with nothing to do changes
# nothing and says so. Never prints a token.
#
#   PLUGIN_SRC=<integrations/hermes/letopis> sync-profiles.sh [--restart]
#
# Settings (environment): HERMES_ROOT (~/.hermes), HERMES_BIN (hermes), LETOPIS_HUB
# (letopis-rs-hub, the container name), LETOPIS_URL (http://127.0.0.1:8790), PLUGIN_SRC
# (required).
set -euo pipefail

HERMES_ROOT="${HERMES_ROOT:-$HOME/.hermes}"
HERMES_BIN="${HERMES_BIN:-hermes}"
LETOPIS_HUB="${LETOPIS_HUB:-letopis-rs-hub}"
LETOPIS_URL="${LETOPIS_URL:-http://127.0.0.1:8790}"
PLUGIN_SRC="${PLUGIN_SRC:-}"
TOKEN_RE='lt_[0-9a-f]{64}'

restart=0
for arg in "$@"; do
  case "$arg" in
    --restart) restart=1 ;;
    *) echo "usage: PLUGIN_SRC=<plugin folder> $0 [--restart]" >&2; exit 2 ;;
  esac
done
if [ -z "$PLUGIN_SRC" ] || [ ! -f "$PLUGIN_SRC/plugin.yaml" ]; then
  echo "PLUGIN_SRC must be the letopis plugin folder (with plugin.yaml)" >&2
  exit 2
fi

declare -A seen_token   # token -> the profile that holds it first (never printed)
changes=()              # what the current profile changed

hermes_cmd() { # <profile> <args...>; the default profile has no -p
  local name="$1"; shift
  if [ "$name" = default ]; then "$HERMES_BIN" "$@"; else "$HERMES_BIN" -p "$name" "$@"; fi
}

env_token() { # <home>: the token in .env, or nothing
  [ -f "$1/.env" ] || return 0
  { grep -E '^LETOPIS_API_TOKEN=' "$1/.env" || true; } | { grep -oE "$TOKEN_RE" || true; } | head -n1
}

same_plugin() { # <dest>
  [ -d "$1" ] && diff -rq -x __pycache__ -x tests "$PLUGIN_SRC" "$1" >/dev/null 2>&1
}

install_plugin() { # <home>
  local dest="$1/plugins/letopis" stage
  same_plugin "$dest" && return 0
  mkdir -p "$1/plugins"
  stage="$(mktemp -d "$1/plugins/.letopis-stage.XXXXXX")"
  cp -R "$PLUGIN_SRC/." "$stage/"
  rm -rf "$stage/tests" "$stage/__pycache__"
  rm -rf "$dest"
  mv "$stage" "$dest"
  chmod 755 "$dest"
  changes+=("plugin installed")
}

new_token() { # <client base>: creates a client, prints only the token
  local base="$1" n out
  for n in "" -2 -3 -4 -5 -6 -7 -8 -9; do
    if out="$(docker exec "$LETOPIS_HUB" letopis client add "$base$n" 2>&1)"; then
      printf '%s\n' "$out" | { grep -oE "$TOKEN_RE" || true; } | head -n1
      return 0
    fi
    case "$out" in *"already exists"*) continue ;; esac
    return 1
  done
  return 1
}

write_env() { # <home> <token>: backup once, then replace the two lines
  local file="$1/.env" tmp
  (
    umask 077
    if [ -f "$file" ] && [ ! -e "$file.bak-letopis" ]; then
      cp -p "$file" "$file.bak-letopis" || exit 1   # no backup, no rewrite
    fi
    tmp="$(mktemp)" || exit 1
    trap 'rm -f "$tmp"' EXIT
    { [ -f "$file" ] && { grep -vE '^(LETOPIS_URL|LETOPIS_API_TOKEN)=' "$file" || true; }
      printf 'LETOPIS_URL=%s\nLETOPIS_API_TOKEN=%s\n' "$LETOPIS_URL" "$2"
    } >"$tmp" || exit 1
    cat "$tmp" >"$file" || exit 1   # keeps the mode and owner of an existing file
  )
}

note_token() { # <name> <home>: a profile left alone still holds its token
  local token
  token="$(env_token "$2")"
  if [ -n "$token" ] && [ -z "${seen_token[$token]:-}" ]; then seen_token[$token]="$1"; fi
  return 0
}

ensure_token() { # <name> <home>
  local name="$1" home="$2" token holder="" base client
  token="$(env_token "$home")"
  [ -z "$token" ] || holder="${seen_token[$token]:-}"
  if [ -n "$token" ] && { [ -z "$holder" ] || [ "$holder" = "$name" ]; }; then
    seen_token[$token]="$name"
    if ! grep -qE '^LETOPIS_URL=.' "$home/.env"; then
      write_env "$home" "$token" || return 1
      changes+=("url set")
    fi
    return 0
  fi
  base="$(printf '%s' "$name" | tr 'A-Z' 'a-z' | tr -c 'a-z0-9-' '-' | cut -c1-30)"
  [ "$name" = default ] && client=hermes || client="hermes-$base"
  token="$(new_token "$client")" || { echo "$name: could not create a Letopis client" >&2; return 1; }
  [ -n "$token" ] || { echo "$name: no token in the client add output" >&2; return 1; }
  write_env "$home" "$token" || return 1
  seen_token[$token]="$name"
  if [ -n "$holder" ]; then
    # Copied from the profile this one was cloned from: moved aside, never deleted.
    if [ -d "$home/letopis-spool" ]; then
      mv "$home/letopis-spool" "$home/letopis-spool.replaced-$(date +%Y%m%d-%H%M%S)" || return 1
    fi
    changes+=("token replaced (was a copy)")
  else
    changes+=("token created")
  fi
}

process() { # <name> <home>
  local name="$1" home="$2" provider
  provider="$(hermes_cmd "$name" config get memory.provider)" \
    || { echo "$name: could not read memory.provider" >&2; return 1; }
  provider="$(printf '%s' "$provider" | tr -d '[:space:]' | tr -d "\"'")"
  if [ -z "$provider" ]; then
    if [ -e "$home/.letopis-sync" ]; then
      note_token "$name" "$home"
      echo "$name: memory off, left alone"; return 0
    fi
    hermes_cmd "$name" config set memory.provider letopis >/dev/null \
      || { echo "$name: could not set memory.provider" >&2; return 1; }
    changes+=("provider set")
  elif [ "$provider" != letopis ]; then
    note_token "$name" "$home"
    echo "$name: uses $provider, left alone"; return 0
  fi
  install_plugin "$home" || { echo "$name: could not install the plugin" >&2; return 1; }
  ensure_token "$name" "$home" || return 1
  [ -e "$home/.letopis-sync" ] || date +%F >"$home/.letopis-sync"
  if [ "${#changes[@]}" -eq 0 ]; then
    echo "$name: ok"
  else
    local list="" c
    for c in "${changes[@]}"; do list="${list:+$list, }$c"; done
    echo "$name: $list"
  fi
}

profiles=("default:$HERMES_ROOT")
for cfg in "$HERMES_ROOT"/profiles/*/config.yaml; do
  [ -f "$cfg" ] || continue
  dir="$(dirname "$cfg")"
  profiles+=("$(basename "$dir"):$dir")
done

failed=0 changed=0
for entry in "${profiles[@]}"; do
  changes=()
  if ! process "${entry%%:*}" "${entry#*:}"; then failed=1; fi
  [ "${#changes[@]}" -eq 0 ] || changed=1
done

if [ "$changed" -eq 0 ]; then
  echo "no changes"
elif [ "$restart" -eq 1 ]; then
  "$HERMES_BIN" gateway restart >/dev/null || { echo "gateway restart failed" >&2; failed=1; }
else
  echo "changes need: hermes gateway restart"
fi
exit "$failed"
