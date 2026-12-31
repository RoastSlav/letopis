# Command line

`-c, --config <CONFIG>` (or `LETOPIS_CONFIG`; default `letopis.toml`) goes before the command:
`letopis -c my.toml serve`. In the Docker stack run commands as `docker compose -f deploy/compose.yml exec hub letopis …`.

```text
Letopis: a self-hosted personal assistant and second brain

Usage: letopis [OPTIONS] <COMMAND>

Commands:
  serve     Run the hub: chat bot, job worker, scheduler
  migrate   Apply database migrations
  capture   Save one capture from the command line
  captures  The saved messages that were never processed: list them, or with `--queue` queue their jobs
  ask       Ask a question
  status    Show model reachability, counts and recent background runs
  settings  Read and change the settings stored in the database
  trust     Let a model receive sensitive personal data (health, money, identity). Asks for `--yes`; nothing is written without it
  untrust   Stop sending sensitive personal data to a model
  secret    Create the master key and store, list and remove secrets
  plugin    Manage plugins: list them, approve what is on disk, enable and disable
  apply     Apply a reviewed plan as one logged, undoable run
  undo      Undo a run: list the latest runs, or undo one by its id
  eval      Run the golden set through the quick pass and print the score table. Every case runs on a fresh scratch store; the real store is never touched
  preview   Print what you would see — the evening review's cards, the morning, the proposal cards, tonight's page candidates — with no model calls and nothing written. Meant for a copy of the database: the clock is moved to `--at`, but the data is read as it is. Exits 1 when any model call was attempted
  vocab     Show or forget the word fixes the quick pass learned
  client    Manage the API clients: named callers of the HTTP API, each with its own token
  passive   Stats, forget and restore of the passive records the collector sends
  web       Set up and manage the web login
  help      Print this message or the help of the given subcommand(s)

Options:
  -c, --config <CONFIG>  Path to the configuration file [env: LETOPIS_CONFIG=] [default: letopis.toml]
  -h, --help             Print help
  -V, --version          Print version
```

## `letopis serve`

```text
Run the hub: chat bot, job worker, scheduler

Usage: letopis serve

Options:
  -h, --help  Print help
```

## `letopis migrate`

```text
Apply database migrations

Usage: letopis migrate

Options:
  -h, --help  Print help
```

## `letopis capture`

```text
Save one capture from the command line

Usage: letopis capture [OPTIONS] <TEXT>

Arguments:
  <TEXT>  The text

Options:
      --follow  Run the check step inline once filing is done, and print what it changed and its question. The queued check job then finds the capture already checked and does nothing
  -h, --help    Print help
```

## `letopis captures`

```text
The saved messages that were never processed: list them, or with `--queue` queue their jobs

Usage: letopis captures <COMMAND>

Commands:
  unprocessed  List the saved messages that were never processed — pending, not imported, and no job ever seen with their key. Changes nothing; with `--queue`, queue their normal job (same key, so twice is once). An old message is then filed with the time it was said, like any late message, and that filing is logged and undoable as always
  help         Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## `letopis captures unprocessed`

```text
List the saved messages that were never processed — pending, not imported, and no job ever seen with their key. Changes nothing; with `--queue`, queue their normal job (same key, so twice is once). An old message is then filed with the time it was said, like any late message, and that filing is logged and undoable as always

Usage: letopis captures unprocessed [OPTIONS]

Options:
      --queue  Queue the listed captures' jobs instead of only listing them
  -h, --help   Print help
```

## `letopis ask`

```text
Ask a question

Usage: letopis ask [OPTIONS] <QUESTION>

Arguments:
  <QUESTION>  The question

Options:
      --show-context  Print the answer's trace — the prompt as sent, the tool calls with their results, whether the answer was forced — before the answer
  -h, --help          Print help
```

## `letopis status`

```text
Show model reachability, counts and recent background runs

Usage: letopis status

Options:
  -h, --help  Print help
```

## `letopis settings`

```text
Read and change the settings stored in the database

Usage: letopis settings <COMMAND>

Commands:
  list     One line per section with where it comes from: file, db or db+file
  get      Show the effective value of a path (or every section) as TOML; secrets show their reference, never their value
  set      Set a path to a value. The value is read as TOML when it is one (`3`, `true`, `'["a"]'`), otherwise taken as text (`07:00`)
  unset    Remove a stored key; the file's value (if any) shows again
  import   Store each non-bootstrap section of the config file that has no database row yet
  history  The latest changes, newest first
  undo     Undo one change, named by the last 6 or more characters of its id
  apply    Ask the running hub to restart and use the stored settings
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## `letopis settings list`

```text
One line per section with where it comes from: file, db or db+file

Usage: letopis settings list

Options:
  -h, --help  Print help
```

## `letopis settings get`

```text
Show the effective value of a path (or every section) as TOML; secrets show their reference, never their value

Usage: letopis settings get [PATH]

Arguments:
  [PATH]  `section.key[.sub]`; leave out for every non-bootstrap section

Options:
  -h, --help  Print help
```

## `letopis settings set`

```text
Set a path to a value. The value is read as TOML when it is one (`3`, `true`, `'["a"]'`), otherwise taken as text (`07:00`)

Usage: letopis settings set <PATH> <VALUE>

Arguments:
  <PATH>   `section.key[.sub]`
  <VALUE>  The value

Options:
  -h, --help  Print help
```

## `letopis settings unset`

```text
Remove a stored key; the file's value (if any) shows again

Usage: letopis settings unset <PATH>

Arguments:
  <PATH>  `section.key[.sub]`

Options:
  -h, --help  Print help
```

## `letopis settings import`

```text
Store each non-bootstrap section of the config file that has no database row yet

Usage: letopis settings import [OPTIONS]

Options:
      --dry-run  Show what would be stored and write nothing
  -h, --help     Print help
```

## `letopis settings history`

```text
The latest changes, newest first

Usage: letopis settings history [OPTIONS]

Options:
      --limit <LIMIT>  How many to show [default: 20]
  -h, --help           Print help
```

## `letopis settings undo`

```text
Undo one change, named by the last 6 or more characters of its id

Usage: letopis settings undo <ID>

Arguments:
  <ID>  The end of the change id, as `history` shows it

Options:
  -h, --help  Print help
```

## `letopis settings apply`

```text
Ask the running hub to restart and use the stored settings

Usage: letopis settings apply

Options:
  -h, --help  Print help
```

## `letopis trust`

```text
Let a model receive sensitive personal data (health, money, identity). Asks for `--yes`; nothing is written without it

Usage: letopis trust [OPTIONS] <PROVIDER>

Arguments:
  <PROVIDER>  The provider's name, as in `[providers.<name>]`

Options:
      --yes   Confirm: the provider may then receive sensitive personal data
  -h, --help  Print help
```

## `letopis untrust`

```text
Stop sending sensitive personal data to a model

Usage: letopis untrust <PROVIDER>

Arguments:
  <PROVIDER>  The provider's name

Options:
  -h, --help  Print help
```

## `letopis secret`

```text
Create the master key and store, list and remove secrets

Usage: letopis secret <COMMAND>

Commands:
  init-key  Create the master key file (64 hex characters, owner-readable only) and print the `[secrets]` lines to add to the config file. Needs no database
  set       Store a secret. The value comes from stdin: piped input is read whole (a multi-line key is fine); on a terminal you are asked for one hidden line
  list      List the stored secret names and when they were last stored; never values
  rm        Delete a secret; refused while the config still refers to it as `secret:<name>`
  help      Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## `letopis secret init-key`

```text
Create the master key file (64 hex characters, owner-readable only) and print the `[secrets]` lines to add to the config file. Needs no database

Usage: letopis secret init-key <PATH>

Arguments:
  <PATH>  Where to write the key; the directory must exist and the file must not

Options:
  -h, --help  Print help
```

## `letopis secret set`

```text
Store a secret. The value comes from stdin: piped input is read whole (a multi-line key is fine); on a terminal you are asked for one hidden line

Usage: letopis secret set <NAME>

Arguments:
  <NAME>  The secret's name: `a-z`, `0-9` and `_`, up to 64 characters

Options:
  -h, --help  Print help
```

## `letopis secret list`

```text
List the stored secret names and when they were last stored; never values

Usage: letopis secret list

Options:
  -h, --help  Print help
```

## `letopis secret rm`

```text
Delete a secret; refused while the config still refers to it as `secret:<name>`

Usage: letopis secret rm [OPTIONS] <NAME>

Arguments:
  <NAME>  The secret's name

Options:
      --force  Delete it even though something refers to it
  -h, --help   Print help
```

## `letopis plugin`

```text
Manage plugins: list them, approve what is on disk, enable and disable

Usage: letopis plugin <COMMAND>

Commands:
  list     Every plugin in `plugins.dir`: version, enabled, approval, secrets, hosts and jobs
  approve  Show what a plugin declares and the digest of what is on disk; with `--yes`, approve exactly that. Nothing is written without `--yes`; then run `letopis settings apply` (restarts the hub) to start it
  enable   Let the hub run a plugin (it must also be approved); then `letopis settings apply`
  disable  Stop the hub running a plugin; then `letopis settings apply`
  run      Run one command the plugin declares, in a process of its own (the hub need not run), and print its output. Notices it sends are printed on stderr
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## `letopis plugin list`

```text
Every plugin in `plugins.dir`: version, enabled, approval, secrets, hosts and jobs

Usage: letopis plugin list

Options:
  -h, --help  Print help
```

## `letopis plugin approve`

```text
Show what a plugin declares and the digest of what is on disk; with `--yes`, approve exactly that. Nothing is written without `--yes`; then run `letopis settings apply` (restarts the hub) to start it

Usage: letopis plugin approve [OPTIONS] <NAME>

Arguments:
  <NAME>  The plugin's name

Options:
      --yes   Confirm: this plugin, as it is on disk now, may run
  -h, --help  Print help
```

## `letopis plugin enable`

```text
Let the hub run a plugin (it must also be approved); then `letopis settings apply`

Usage: letopis plugin enable <NAME>

Arguments:
  <NAME>  The plugin's name

Options:
  -h, --help  Print help
```

## `letopis plugin disable`

```text
Stop the hub running a plugin; then `letopis settings apply`

Usage: letopis plugin disable <NAME>

Arguments:
  <NAME>  The plugin's name

Options:
  -h, --help  Print help
```

## `letopis plugin run`

```text
Run one command the plugin declares, in a process of its own (the hub need not run), and print its output. Notices it sends are printed on stderr

Usage: letopis plugin run <NAME> <COMMAND> [ARGS]...

Arguments:
  <NAME>     The plugin's name
  <COMMAND>  The command, as the manifest declares it
  [ARGS]...  Arguments for the command

Options:
  -h, --help  Print help
```

## `letopis apply`

```text
Apply a reviewed plan as one logged, undoable run

Usage: letopis apply [OPTIONS] <FILE>

Arguments:
  <FILE>  Path to the plan JSON file

Options:
      --dry-run  Show the plan's lines and write nothing
  -h, --help     Print help
```

## `letopis undo`

```text
Undo a run: list the latest runs, or undo one by its id

Usage: letopis undo [RUN]

Arguments:
  [RUN]  The run to undo: a full id, or a suffix of at least 6 characters of it. Without it, the latest 20 runs are listed, one per line

Options:
  -h, --help  Print help
```

## `letopis eval`

```text
Run the golden set through the quick pass and print the score table. Every case runs on a fresh scratch store; the real store is never touched

Usage: letopis eval [OPTIONS]

Options:
      --model <MODEL>  File every case with this model instead of the configured quick-pass model
      --cases <FILE>   Run the cases from this JSON file instead of the store's golden set
      --json           Print the report as JSON
      --min <SCORE>    Exit 1 when the total is below this score (0–1)
  -h, --help           Print help
```

## `letopis preview`

```text
Print what you would see — the evening review's cards, the morning, the proposal cards, tonight's page candidates — with no model calls and nothing written. Meant for a copy of the database: the clock is moved to `--at`, but the data is read as it is. Exits 1 when any model call was attempted

Usage: letopis preview --at <AT> --confirm-db <CONFIRM_DB> <WHAT>

Arguments:
  <WHAT>
          What to show

          Possible values:
          - review:  The evening review's cards and whether it would send
          - morning: The morning message
          - cards:   The proposal cards the next morning would offer
          - pages:   Tonight's page candidates
          - all:     Every section, in that order

Options:
      --at <AT>
          The local time to act as "now", like 2026-12-18T19:00 (the config's zone)

      --confirm-db <CONFIRM_DB>
          The database name to read; must match the config's

  -h, --help
          Print help (see a summary with '-h')
```

## `letopis vocab`

```text
Show or forget the word fixes the quick pass learned

Usage: letopis vocab <COMMAND>

Commands:
  list    Print every word fix as `heard → right`, oldest first
  remove  Forget one word fix. Text it already rewrote is not changed back
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## `letopis vocab list`

```text
Print every word fix as `heard → right`, oldest first

Usage: letopis vocab list

Options:
  -h, --help  Print help
```

## `letopis vocab remove`

```text
Forget one word fix. Text it already rewrote is not changed back

Usage: letopis vocab remove <HEARD>

Arguments:
  <HEARD>  The heard word of the fix to forget

Options:
  -h, --help  Print help
```

## `letopis client`

```text
Manage the API clients: named callers of the HTTP API, each with its own token

Usage: letopis client <COMMAND>

Commands:
  add      Add a client and print its token once
  list     List every client: name, trusted, created, revoked, last call, scopes
  revoke   Revoke a client: its token stops working
  scopes   Show a client's scopes, or add and remove some
  trust    Let a client be shown `Sensitive` items. Needs `--yes`; nothing is written without it
  untrust  Stop showing a client `Sensitive` items
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## `letopis client add`

```text
Add a client and print its token once

Usage: letopis client add [OPTIONS] <NAME>

Arguments:
  <NAME>  The client's name: 1-40 characters of a-z, 0-9 and -

Options:
      --trusted        Let this client see `Sensitive` items. Change it later with `client trust` or `client untrust`
      --scope <SCOPE>  What the client may call: read, write, collect, voice or plugin:<name>; repeat for several. Without any: read and write
  -h, --help           Print help
```

## `letopis client list`

```text
List every client: name, trusted, created, revoked, last call, scopes

Usage: letopis client list

Options:
  -h, --help  Print help
```

## `letopis client revoke`

```text
Revoke a client: its token stops working

Usage: letopis client revoke <NAME>

Arguments:
  <NAME>  The client's name

Options:
  -h, --help  Print help
```

## `letopis client scopes`

```text
Show a client's scopes, or add and remove some

Usage: letopis client scopes [OPTIONS] <NAME>

Arguments:
  <NAME>  The client's name

Options:
      --add <SCOPE>     A scope to add; repeat for several
      --remove <SCOPE>  A scope to remove; repeat for several
  -h, --help            Print help
```

## `letopis client trust`

```text
Let a client be shown `Sensitive` items. Needs `--yes`; nothing is written without it

Usage: letopis client trust [OPTIONS] <NAME>

Arguments:
  <NAME>  The client's name

Options:
      --yes   Confirm
  -h, --help  Print help
```

## `letopis client untrust`

```text
Stop showing a client `Sensitive` items

Usage: letopis client untrust <NAME>

Arguments:
  <NAME>  The client's name

Options:
  -h, --help  Print help
```

## `letopis passive`

```text
Stats, forget and restore of the passive records the collector sends

Usage: letopis passive <COMMAND>

Commands:
  stats    How much passive data there is: the total, the newest client and the counts per client and kind
  forget   Forget everything one client sent. Without `--yes` only the count prints; with it the rows are written to a file under `<data_dir>/passive-forgotten/` first, then deleted. `--location` narrows to one exact source (chatgpt, claude.ai, discord)
  restore  Put records back from a file `forget --yes` wrote
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## `letopis passive stats`

```text
How much passive data there is: the total, the newest client and the counts per client and kind

Usage: letopis passive stats

Options:
  -h, --help  Print help
```

## `letopis passive forget`

```text
Forget everything one client sent. Without `--yes` only the count prints; with it the rows are written to a file under `<data_dir>/passive-forgotten/` first, then deleted. `--location` narrows to one exact source (chatgpt, claude.ai, discord)

Usage: letopis passive forget [OPTIONS] --client <NAME>

Options:
      --client <NAME>        The client's name
      --kind <KIND>          Only this kind: visit, file or chat
      --location <LOCATION>  Only this exact location (chatgpt, claude.ai, discord)
      --yes                  Confirm: write the rows to a file, then delete them
  -h, --help                 Print help
```

## `letopis passive restore`

```text
Put records back from a file `forget --yes` wrote

Usage: letopis passive restore <FILE>

Arguments:
  <FILE>  The jsonl file

Options:
  -h, --help  Print help
```

## `letopis web`

```text
Set up and manage the web login

Usage: letopis web <COMMAND>

Commands:
  init      Set the web login up: a fresh password, an authenticator seed and eight recovery codes, printed once. Needs a master key
  reset     Replace the password, the seed and the recovery codes, and end every web session
  sessions  List the web sessions by id prefix — never a full session id — and how many recovery codes are left
  revoke    End web sessions: by id prefix, or every one with `--all`
  help      Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## `letopis web init`

```text
Set the web login up: a fresh password, an authenticator seed and eight recovery codes, printed once. Needs a master key

Usage: letopis web init

Options:
  -h, --help  Print help
```

## `letopis web reset`

```text
Replace the password, the seed and the recovery codes, and end every web session

Usage: letopis web reset

Options:
  -h, --help  Print help
```

## `letopis web sessions`

```text
List the web sessions by id prefix — never a full session id — and how many recovery codes are left

Usage: letopis web sessions

Options:
  -h, --help  Print help
```

## `letopis web revoke`

```text
End web sessions: by id prefix, or every one with `--all`

Usage: letopis web revoke [OPTIONS] [PREFIX]

Arguments:
  [PREFIX]  The start of a session id, as `sessions` shows it

Options:
      --all   End every web session
  -h, --help  Print help
```
