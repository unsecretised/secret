# 0002: Identity choices

Date: 2026-12-22

| Choice | Reason |
|---|---|
| Sign-in asks for no handle | The device offers its own passkeys, and the server never confirms who has an account |
| Bearer tokens, no cookies | Browsers never attach them on their own, so other sites cannot make requests as the user |
| Tokens and codes stored as plain SHA-256 | They hold at least 80 random bits, so slow password hashing adds nothing |
| Passkey exchanges kept in memory | They last 5 minutes. A restart only means trying again |
| The first account is decided under a database lock | Two people finishing at once cannot both become admin |
| API tokens cannot manage passkeys, sessions, tokens, roles, or permissions | A leaked token must not be able to take over an account |
| `permissions.manage` comes only with the admin role | Anyone holding it could make themselves an admin |
| Rate limits are per client address, in memory | One server process. Forwarding headers are only believed from this machine |
| Setup code placed after `#` in the link | Browsers do not send that part, so it stays out of logs |
| Database passwords in a file only the owner can read | Only used if Postgres asks for passwords. Any program running as the owner could read the Keychain entry of an unsigned binary just as easily |

## Checked by hand
These need tools the test suite does not have. All were run on 2026-12-22 on macOS 27.0.
- The registration page in Chrome 159 with a virtual passkey: first account, second account, approval, sign-in, and recovery.
- Onboarding in a real terminal.
- Setup against a Postgres server that requires passwords.
- Installing, reinstalling, and removing the background service.

## Known limits
- Native Apple passkeys are untested, because they need the public domain and a signed app.
- The audit log can be written but there is no way to read it through the API yet.
