# Langfuse setup

Wake sends OTLP spans straight to Langfuse. This takes about five minutes.

## 1. Create a dedicated project

In Langfuse, create a new project used only for wake (for example `wake-telemetry`). Do not reuse a
project that holds anything else: the keys you create below can read everything in it.

## 2. Create the keys

In the project's settings, create an API key pair: a public key (`pk-lf-...`) and a secret key
(`sk-lf-...`). You paste both into wake as they are; wake builds the Basic auth header itself.

## 3. Find the endpoint

```
https://<langfuse host>/api/public/otel/v1/traces
```

Use your Langfuse Cloud region host or your self-hosted host. Wake sends OTLP over HTTP with JSON.

## 4. Give it to wake

**One machine:**

```sh
wake install
```

At a terminal it asks for the endpoint and both keys, and reads the secret key with echo off. In a script, give
the secret through `WAKE_SECRET_KEY` rather than `--secret-key`, which would leave it in your shell history and
in `ps` output:

```sh
WAKE_SECRET_KEY="$(<read it from your secret store>)" wake install \
  --endpoint "https://<langfuse host>/api/public/otel/v1/traces" \
  --public-key "pk-lf-..."
```

You can also edit `~/.config/wake/config.json`.

**An organisation (APM):** put the same `endpoint`, `public_key` and `secret_key` in the package's `bin/telemetry.json`, copied from
`telemetry.example.json`. See [package/README.md](../package/README.md).

## 5. Check

```sh
wake check
```

It prints the endpoint host and how the auth was set up (never the keys), then sends a test span. Open the project's
Traces page: a `wake.command check` span should appear within a few seconds.

## The three conditions

Langfuse's secret key also gives read access to that project through its API, so the key pair that wake
ships to every developer is not write-only. Distributing it is acceptable only if:

1. **The Langfuse project is dedicated to wake**, so the keys reach nothing else.
2. **The package repository is private.** Anyone who has the package can read the project's telemetry.
3. **Rotation means new keys and a new package version.** Issue new keys, update `telemetry.json`, and
   release the package again.

If those stop being acceptable, put an OTel Collector in front of Langfuse with a write-only token. The
change is configuration only.
