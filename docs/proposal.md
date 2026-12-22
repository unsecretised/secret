# Secret: architecture proposal

Status: **approved by the owner on 2026-12-22**. The owner's decisions are in section 6.

## 1. What the host looks like

Measured on the target Mac (M6, 32 GB, 12 cores, macOS 27.0):

| Item | Finding | Consequence |
|---|---|---|
| Rust | 1.100.0 | Fine |
| PostgreSQL | 19.0 running, pgvector 0.8.7 available | Fine. The current login role is a superuser, so Secret needs its own role (section 4) |
| oMLX | 0.8.7 on port 8000, API key required | Has embeddings, rerank, and transcription routes. `/health` reports model memory without a key |
| oMLX memory | 20.5 GB in use against a 25.1 GB ceiling, one model loaded | See decision 1 |
| GPU use | 98% in one sample, 0% in eight later samples | Needs smoothing. See decision 1 |
| Port 8787 | Used by Patrick | Secret defaults to `127.0.0.1:8420` |
| Tangled | `tangled` 0.1.0, from the `tangled/tap` Homebrew tap | Has issue create, close, edit, label, assign |
| Sandbox runtimes | Docker installed but stopped, Podman machine never started, Apple `container` not installed | See decision 4 |
| Others | `github-mcp-server`, `cloudflared`, `claude`, `yt-dlp`, `ffmpeg` present | Sign-in state not checked yet |

## 2. Processes

```text
client apps ──HTTPS──> cloudflared (optional) ──> secret serve (127.0.0.1:8420)
                                                    │
        ┌──────────────┬──────────────┬─────────────┼──────────────┐
    PostgreSQL     model endpoints   APNs      host worker     sandbox VMs
                   (oMLX, remote)              (admin code)    (everyone else)
```

- `secret serve` is one process. It never runs agent code itself.
- The host worker and sandboxes are child processes. They call back through the Python SDK using a short-lived token tied to one user, profile, chat, and tool call.
- The CLI uses the same crates and talks to Postgres directly, so admin recovery works when the server is down.

## 3. Crates

| Crate | Owns | Depends on |
|---|---|---|
| `secret-types` (added) | IDs, events, errors, permission types | none |
| `secret-db` | Pool, migrations, all SQL | types |
| `secret-settings` (added) | Typed registry, resolution, history | db |
| `secret-auth` (added) | Passkeys, sessions, tokens, user management | db, settings |
| `secret-models` | Endpoint clients, stream normalising, fallback | types |
| `secret-memory` | Core memory, chunking, retrieval, indexing | db, models |
| `secret-exec` | Process, Python, sandbox, host traits | types |
| `secret-tools` | Tool trait, built-ins, MCP client | exec, memory, settings |
| `secret-scheduler` | Queue, cron, jobs, services | db, exec |
| `secret-core` | Agent loop, context building | all of the above |
| `secret-api` | Routes, rate limits, SSE, OpenAPI | core |
| `secret-cli` | The `secret` binary and TUI | api |

Three crates are added to the suggested list so that settings and shared types do not create dependency cycles.

### Key mechanisms

**Agent loop.** Each run is a persisted state machine: `queued → warming → running → waiting_user | waiting_job → queued … → done | failed | stopped | interrupted`. Every transition is a database write. On restart, `running` becomes `interrupted`, and its tool calls are never repeated.

**Streaming.** Events go to Postgres with a per-run sequence number, then to subscribers. Clients use server-sent events and resume with `Last-Event-ID`. Text deltas are batched about every 50 ms to limit writes, and compacted into the final message when the run ends.

**Settings.** One Rust definition per setting: key, type, default, allowed scopes, required permission, whether it needs confirmation, whether it needs a restart. At startup the registry produces a `GET/PUT/DELETE /v1/settings/<key>` route, a tool schema, and OpenAPI entries for each one.

**Permissions.** One function, `authorize(actor, action, resource)`, is used by routes, tools, and the SDK. The effective permission is user ∩ profile ∩ tool policy. An approval is stored against a hash of the exact arguments, so approving one command cannot approve a different one.

**Queue.** The check and the start happen in one transaction holding a Postgres advisory lock. User chats rank ahead of automatic ones, and rank rises with waiting time so nothing starves.

**Retrieval.** Vector and full-text results are merged with reciprocal rank fusion, then optionally reranked. User and profile filters are in the SQL of both queries.

**Secrets.** Credentials are encrypted with XChaCha20-Poly1305. The master key lives in the macOS Keychain.

## 4. Database

Conventions: UUIDv7 keys, `timestamptz`, and `user_id` on every private table.

Isolation has two layers. Every query filters by user, and row-level security enforces it again using a per-transaction `app.user_id`. Superusers bypass row-level security, so onboarding creates two roles: `secret_owner` for migrations and an unprivileged `secret_app` for the server.

| Area | Tables |
|---|---|
| Identity | `users` (role, status), `passkeys`, `sessions`, `api_tokens` (hash, scopes), `recovery_codes` (hash), `setup_code`, `permission_overrides` |
| Settings | `settings` (key, scope, scope_id, value), `setting_changes` (old, new, actor, undone_by) |
| Models | `endpoints` (locality, concurrency limit), `models` (capabilities), `model_roles` (role, scope, position) |
| Credentials | `credentials` (owner, kind, ciphertext, nonce, key version) |
| Profiles | `profiles`, `profile_tool_access` |
| Chats | `chats`, `messages` (parent_id for branches), `message_parts` (text, thinking, tool call, tool result, attachment), `chat_summaries`, `attachments` |
| Runs | `runs` (state, trigger, priority, usage, timing), `run_events` (run_id, seq), `tool_calls`, `approvals` (argument hash), `questions` |
| Memory | `core_memory`, `memories` (source, last_used_at, superseded_by), `documents`, `chunks` (tsvector), `embeddings`, `memory_uses` (which run used what) |
| Tools | `tools`, `tool_versions`, `tool_policies`, `skills`, `mcp_servers`, `mcp_tools` |
| Execution | `jobs` (exit code, output path), `services`, `service_events` |
| Automation | `cron_jobs`, `cron_runs`, `webhooks`, `webhook_deliveries` |
| Files | `artifacts`, `artifact_versions` (sha256, size, path) |
| Sharing | `chat_shares` (frozen snapshot), `file_shares` (token hash, expiry, limits) |
| Notifications | `devices`, `notification_prefs`, `notifications` |
| Operations | `audit_log` (append only), `idempotency_keys` |

Notes:
- **Branches:** messages form a tree. `chats.head_message_id` marks the visible branch, so edit and regenerate never overwrite anything.
- **Embeddings:** rows are keyed by `(chunk_id, model_id)`, with one partial HNSW index per model. Changing model builds the new set beside the old one, then switches.
- **Shares:** a chat share stores its own copy of the approved content. It never reads from the live chat.

Each milestone adds only the tables it needs.

## 5. Crate choices

Versions checked on crates.io on 2026-12-22.

| Crate | Version | Note |
|---|---|---|
| axum | 0.8.9 | |
| tokio | 1.55.0 | |
| sqlx | 0.9.1 | pgvector 0.4.2 supports it |
| webauthn-rs | 0.6.3 | |
| rmcp | 3.16.0 | Uses axum 0.8, matching ours |
| utoipa / utoipa-axum | 6.0.0 / 0.3.0 | Requires axum 0.8.4 or later |
| ratatui | 0.30.2 | |
| keyring | 4.2.0 | |
| jsonschema | 0.67.0 | Tool argument validation |
| croner | 5.1.0 | |
| Chromium | Debian | Browser tool, spoken with directly. See decision 0006 |
| p256 | 0.14.0 | Signs requests to APNs, which are sent with reqwest. See decision 0007 |

## 6. Decisions

Answered by the owner on 2026-12-22.

| # | Question | Decision |
|---|---|---|
| 1 | What `resource_usage` measures | The highest of GPU, memory, and CPU |
| 2 | Shared links in a browser | One minimal read-only page, rendered by the server, no JavaScript |
| 3 | First passkey | One small registration page that asks for the setup code |
| 3a | Passkey domain | Asked for during setup, and kept in `auth.passkey_domain` |
| 3b | Apple app | Set with `auth.apple_app_ids`, as team ID, dot, bundle ID |
| 3c | APNs, for milestone 7 | Key ID, team ID, and topic are the settings `apns.key_id`, `apns.team_id`, and `apns.topic`. The private key file (.p8) will be stored encrypted, be replaceable, and never be put in this repository |
| 4 | Sandbox | Apple `container`, one VM per user |
| 5 | Tangled CLI | `tangled` from `tangled/tap`, the only one installed. The owner did not object, but did not confirm it explicitly |
| 6 | Instagram | Secret signs in to an Instagram account. Every reel or post sent to it by a configurable user is transcribed. Postponed by the owner on 2026-12-22 |
| 7 | Shared integrations | Each user connects their own GitHub and Tangled. Claude Code and Instagram are admin only unless granted |

Consequences to plan for:

- **Decision 1:** with one model loaded, this Mac's model memory was at 82% (20.5 of 25.1 GB). The formula projects that to 164%, so local chats will normally run one at a time. Remote endpoints are unaffected.
- **Decision 4:** needs `brew install container` before milestone 5. Host-only networks still let a VM reach services listening on all of the Mac's interfaces, so milestone 5 must block and test that. Sandboxes default to 1 GB each and stop when idle.
- **Decision 6:** the access method is still open. Reading an account's direct messages needs either Meta's official messaging API, which has account-type requirements, or an unofficial client, which risks the account being restricted. Research this before milestone 8 and confirm the method with the owner.

## 7. Limits to accept knowingly

- **Admin code is not contained.** It runs as your macOS user, so it could read Secret's files or its Keychain entry. Approval prompts reduce this risk but do not remove it.
- **Prompt injection cannot be fully prevented.** Marking content as untrusted helps. The real protection is that risky actions need approval.
- **Sandboxed users have no macOS APIs.** Calendar and Reminders need granted host access.

## 8. Milestone 1 scope

**Builds:** the workspace, first migrations (`users`, `settings`, `setting_changes`, `audit_log`), the settings registry with generated routes, `/health` and readiness, `secret serve`, `status`, and `doctor`, CI, and `docs/decisions/`.

**Temporary limit:** there is no sign-in until milestone 2, so settings routes refuse all requests unless the server is started in a development mode that only accepts local connections.

**Done when:** a clean checkout builds, migrates, and serves; tests pass against real Postgres; settings precedence and undo are tested; and clippy, formatting, and the dependency audit pass.
