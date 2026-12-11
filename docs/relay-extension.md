# Relay Extension

## Overview

- **Purpose**: show a Relay session's system diff beside the code its agents edited, in Relay's Changes view.
- **Scope**: the bundle in `relay-extension/`, the worker `tekdek relay-ext serve`, and the commands `relay tekdek ...`.
- **Approach**: tekdek plugs into Relay through Relay Extension Contract v1. Relay hosts no tekdek code. Relay starts the worker, sends it route requests, and gives it the payloads of recorded edits.
- **Boundaries**: the worker only reads. Only `relay tekdek attach|freeze|index` writes, and only under the extension data folder. The extension runs on macOS and Linux, as Relay does.
- **Outcome**: one tekdek binary gives Relay the Changes view, with the evidence tier of each session.

## Install

Build or install tekdek, then install it into Relay:

```sh
tekdek relay-ext install
```

The command stages the bundle with `manifest.json` bound to this tekdek binary (`backend.command` and `cli.command` are its full path), and runs `relay extension install <bundle>`. Use `--relay <relay-bin>` when `relay` is not on `PATH`.

To install the bundle by hand, run `relay extension install relay-extension`. Then the manifest runs `tekdek` from `PATH`.

## Bundle

| File | Content |
| --- | --- |
| `relay-extension/manifest.json` | The contract v1 manifest: name, view, routes, worker, and CLI. |
| `relay-extension/ui/tekdek.js` | The Changes view. It reads its routes under `hooks.apiBase` (default `/ext/tekdek/api`). |
| `relay-extension/ui/tekdek.css` | The view's styles, on Relay's `--ov-*` tokens. |

## Worker protocol

Relay runs `tekdek relay-ext serve` and talks to it on standard input and output, one JSON document a line.

| Direction | Document |
| --- | --- |
| Relay to worker | `{"id", "route", "query": [[name, value]], "session"}` |
| Worker to Relay | `{"id", "status", "body"}` |
| Worker to Relay, during a request | `{"id", "host": "edit_payloads", "items": [[thread, ordinal]]}` |
| Relay to worker, the answer | `{"id", "payloads": [text or null]}` in item order |

`session` is `null` when Relay knows no session for the key, or `{key, threadId, roots, contributors, edits}`. Each edit holds its metadata only: `thread`, `run`, `turn`, `ordinal`, `status`, `at`, `contributorId`, and `payloadLen`. The worker keeps the edit counts of each item in memory, by `(thread, ordinal, at, status, payloadLen)`, so it asks for a payload again only when T3 rewrites the item.

| Route | Query | Body |
| --- | --- | --- |
| `/changes` | `session` | Edited files, contributors, coverage, artifacts, and the evidence tier. |
| `/change` | `session`, `revision`, `id`, `cursor` | One file's edits in date order, 25 a page. Only that page's payloads are fetched. |
| `/system` | `session`, `artifact` | One artifact: a Before and After diff, a flow, an index, or a structural diff. |

A bad parameter answers 400, an unknown session, id, or route answers 404, and a worker failure answers 500. Each body has `{"error"}`.

## Evidence

The worker finds artifacts in the `.tekdek` store of each folder that Relay names for the session, and in the session's attachments. It checks each artifact against tekdek's own types. An artifact of an older schema is `stale_schema`, and the page shows the versions and nothing of its contents.

| Tier | Label | Source |
| --- | --- | --- |
| 1 | Verified system diff | A diff that `relay tekdek freeze` attached after `tekdek diff verify` passed. |
| 2 | Attached system diff | A diff that `relay tekdek attach` attached. |
| 2 | Reference flow | A diff or a flow in a session folder's store. |
| 2 | Indexed structure | An index graph. |
| 3 | Offline structural diff | Two index graphs from `relay tekdek index --base --head`. |
| 4 | Recorded file edits | The edits T3 recorded, with no artifact. |

## Commands

Relay runs `tekdek relay-ext cli <command>` for `relay tekdek <command>`. Relay sets `RELAY_EXT_DATA_DIR` (default `~/.relay/ext-data/tekdek`) and `RELAY_BIN` (default `relay`).

`<session>` is a T3 thread id, a Relay session key, or `--latest`. A session key and `--latest` are resolved with `relay resolve-session`.

| Command | Effect |
| --- | --- |
| `relay tekdek attach <session> <file> [--name <n>]` | Checks a diff, a flow, a flow's `current.json`, or an index, and attaches it. |
| `relay tekdek freeze <session> [--repo <root>] [--name <diff>]` | Verifies `<root>/.tekdek/diffs/<diff>.json` with tekdek, then attaches the verified bytes. A file that changes during the verify is refused. |
| `relay tekdek index <session> [--repo <root>] [--base <ref> --head <ref>] [--name <n>]` | Indexes the repo offline and attaches the index, or the structural diff of two commits. |
| `relay tekdek list [<session>]` | Lists the attached artifacts. |

The data folder is private (`0700`), and each record and blob is private (`0600`). A record is written atomically under a lock, so concurrent attaches keep every entry.
