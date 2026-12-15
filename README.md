# wake

[![CI](https://github.com/SupermodularAI/agents-wake/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/SupermodularAI/agents-wake/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/SupermodularAI/agents-wake?display_name=tag&sort=semver)](https://github.com/SupermodularAI/agents-wake/releases)
[![License](https://img.shields.io/github/license/SupermodularAI/agents-wake?cacheSeconds=3600)](LICENSE)

Wake is a small binary that Claude Code hooks call to report which skills, subagents, MCP tools and
commands a developer uses. It sends one OTLP span per use to an endpoint you choose, Langfuse
included, so a team can see reach, cost, latency and errors per primitive.

It runs inside the hooks. There is no daemon, and it never prints or fails: `wake emit` always exits 0.

## What it sends

Only the fields below, and only values that pass a strict token check (letters, digits and `._:@+_-`).
A value that fails the check is dropped, not truncated.

| Attribute | Meaning |
| --- | --- |
| `wake.harness`, `wake.harness.version` | `claude-code` and its version |
| `wake.primitive.kind`, `wake.primitive.name` | skill, subagent, mcp_tool or command, and its name |
| `wake.primitive.version`, `wake.plugin`, `wake.marketplace` | from the plugin that provides it; absent if local |
| `wake.primitive.context_tokens` | estimated size of the skill or agent file |
| `wake.invoker`, `wake.outcome` | user, model or nested; ok, error or interrupted |
| `wake.window.duration_ms`, `.tool_calls`, `.tool_errors`, `.tools` | what happened while the primitive was active |
| `wake.mcp.*` | per-server call, error and duration totals for MCP tools |
| `gen_ai.request.model`, `gen_ai.usage.input_tokens`, `.output_tokens`, `.cache_read_input_tokens`, `.cache_creation_input_tokens` | from the transcript's usage; absent when unknown. `input_tokens` is the total input, cached tokens included (OTel semconv; Langfuse subtracts the cache fields). Langfuse prices them |
| `langfuse.observation.type` | `generation` on spans that carry a model or tokens |
| `langfuse.observation.level` | `ERROR` when the outcome is error, `WARNING` when interrupted; absent otherwise |
| `langfuse.version` | the primitive's version, so Langfuse can group by it; absent if local |
| `langfuse.trace.name` | the repository, same value as `wake.repo` |
| `gen_ai.operation.name`, `gen_ai.agent.name`, `gen_ai.tool.name` | OTel GenAI names: `invoke_agent` and the agent for subagents, `execute_tool` and the tool for MCP tools |
| `session.id`, `wake.session.id` | the Claude Code session |
| `user.id`, and `wake.user.hash` or `wake.user.email` | a salted HMAC of your email (the default), or the email itself with `identity: email` |
| `wake.repo` | `host/group/name` of the `origin` remote. Never a local path |
| `wake.inventory` | on `SessionStart`: the installed skills, agents and plugins as `kind:name@version` |

**It never sends** prompt or response text, tool inputs or outputs, Bash commands, file contents, file
paths or local repository paths. It does not read the generic `OTEL_EXPORTER_OTLP_*` variables, on
purpose: other tools use them, and following them would silently redirect wake.

## Install

### Open-source path (one machine)

```sh
curl -fsSL https://raw.githubusercontent.com/SupermodularAI/agents-wake/main/install.sh | sh
wake install
```

`install.sh` downloads the binary for your platform (macOS or Linux, arm64 or x86_64) from the latest
release, verifies its SHA-256 against `checksums.txt`, and puts it in `~/.local/bin`. Set
`WAKE_INSTALL_DIR` to put it elsewhere. It never uses sudo.

`wake install` writes the complete config to `~/.config/wake/config.json` (or
`$XDG_CONFIG_HOME/wake/config.json` when that is set) with mode 0600, and adds its three hooks
(`SessionStart`, `Stop`, `SessionEnd`) to `~/.claude/settings.json`. At a terminal it asks for the endpoint,
public key and secret key, and reads the secret with echo off. In a script, pass `--endpoint URL` and
`--public-key K` and put the secret in `WAKE_SECRET_KEY`, or fill them in by hand afterwards (see
Configuration). `--secret-key K` also works, but it leaves the secret in your shell history and in `ps` output. It
only prompts for values that are not set yet, keeps every value you do not pass a flag for, and refuses to
touch a `settings.json` that is not plain JSON. Re-run it any time; to change a value, re-run it with that
flag (for example `wake install --endpoint URL`).

### Organisation path (APM)

An organisation copies [`package/`](package/README.md) into its own private repository, adds its
`telemetry.json` and the release binaries, and developers run:

```sh
apm install <package>@<marketplace> --target claude -g
```

On this path the organisation's `telemetry.json` decides the endpoint, keys and identity. A developer can turn
wake off with `WAKE_DISABLED`, and nothing else; to send to your own backend, use the open-source path instead.

## Check it works

```sh
wake check
```

Prints where the endpoint, auth and identity came from (never keys, header values or the path), then
sends one test event. It exits 0 if the event was delivered. A Langfuse setup walk-through is in
[docs/langfuse-setup.md](docs/langfuse-setup.md).

## Configuration

Wake is configured by a file only. `wake install` writes it (the flags above set each value), and you only
fill in the endpoint and the two keys:

```json
{
  "endpoint": "https://<langfuse host>/api/public/otel/v1/traces",
  "public_key": "pk-lf-...",
  "secret_key": "sk-lf-...",
  "headers": {},
  "identity": "anonymous",
  "identity_salt": "<random, created by wake install>"
}
```

Wake builds the Basic auth header from the two keys. `headers` is for other backends, and an `Authorization`
header set there wins over the keys. Empty strings count as unset.

| Field | Effect |
| --- | --- |
| `endpoint` | OTLP/HTTP traces URL. Must be `https://`, or `http://` for localhost |
| `public_key`, `secret_key` | Key pair; wake sends `Authorization: Basic base64(public_key:secret_key)` |
| `headers` | Other headers, as an object |
| `identity` | `anonymous` (default) or `email` |
| `identity_salt` | Salt for the anonymous hash (below) |

Resolution order, per setting: `telemetry.json` next to the binary, then `~/.config/wake/config.json`
(`$XDG_CONFIG_HOME/wake/config.json` when `XDG_CONFIG_HOME` is an absolute path).

There are no environment variables for these settings, on purpose. Claude Code hooks inherit the `env` block
of a repository's `.claude/settings.json`, so a variable would let any cloned repository send your telemetry
to its own server or turn on email identity. For the same reason wake ignores `HOME`, `XDG_CONFIG_HOME` and
`XDG_STATE_HOME` when they are relative paths. The one variable wake reads is `WAKE_DISABLED` (below), which
can only turn it off.

Identity is anonymous by default: `wake.user.hash` is HMAC-SHA256 of your email with the `identity_salt`
from the config file (there is no variable for it). `wake install` creates a random salt when there is none,
so each machine gets its own hash. To get the same hash for a person on every machine, set a shared
organisation secret as `identity_salt` instead; `wake install` keeps a salt you put in its config file.
Without a salt, anonymous mode sends no user at all rather than an unsalted hash. To send the email itself,
set `"identity": "email"` (`wake install --identity email`).

If a send fails, the event is queued in `$XDG_STATE_HOME/wake` (default `~/.local/state/wake`) and retried by
the next `wake emit`. The queue holds at most 1,000 events or 7 days.

### Turning it off

`WAKE_DISABLED=1` works at four levels:

- **One command:** `WAKE_DISABLED=1 claude`
- **Every session:** `export WAKE_DISABLED=1` in your shell profile
- **One user, any shell:** in the `env` block of `~/.claude/settings.json`: `{"env": {"WAKE_DISABLED": "1"}}`
- **One repository** (client work, for example): the same `env` block in that repository's
  `.claude/settings.local.json`, which Claude Code passes to the hooks of sessions started there

## Uninstall

```sh
wake uninstall            # removes wake's hooks from ~/.claude/settings.json
wake uninstall --purge    # also removes ~/.config/wake and the state directory
```

The binary stays where it is; delete it yourself. Hooks installed by APM are not touched by
`wake uninstall`; remove them with `apm uninstall -g <package>`.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Security reports: [SECURITY.md](SECURITY.md). MIT licensed.
