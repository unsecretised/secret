# 0001: Foundation choices

Date: 2026-12-22

| Choice | Reason |
|---|---|
| sqlx with runtime-checked queries, not the `query!` macros | The macros need a live or cached database at build time. All SQL is in `secret-db`, and its tests run against real Postgres |
| `time` for dates, not `chrono` | chrono is marked unmaintained (RUSTSEC-2026-0543). sqlx and utoipa both support `time` |
| Two Postgres roles and row-level security | A forgotten `WHERE user_id` then returns nothing instead of another user's data. The server refuses to start as a role that bypasses this |
| Identity set per transaction with `set_config(..., true)` | It ends with the transaction, so pooled connections cannot leak it |
| utoipa for fixed routes, registry for setting routes | Setting routes do not exist as functions, so a derive macro cannot describe them |
| Setting history is append-only, and undo is a new change | Nothing is lost, and undo can be undone |
| Agent tool schemas have no `confirm` field | The agent must not be able to confirm a security change for its user |
| Development mode checks `Host` and `Origin` | It has no credential, so a web page in the user's browser could otherwise call it |
| cargo-audit installed into `.tools/` | Keeps the developer's own Cargo tools untouched |

## Known limits
- With Postgres's local trust setting (Homebrew's default), any program running on this Mac can connect as any role.
