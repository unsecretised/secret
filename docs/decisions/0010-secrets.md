# 0010: Secrets for code

Date: 2026-12-24

| Choice | Reason |
|---|---|
| Code is given secrets by name, as environment variables | The value never has to be in a chat, a tool call, or an approval |
| Each call lists the ones it needs | Other commands do not get them, and the approval can say which are used |
| Using one asks, even if the tool is allowed, unless the secret is allowed too | "Always allow `run_python`" was not meant for keys that are added later |
| A custom tool's secrets belong to its version | They are shown and approved together with the code |
| Values are hidden while output is written, before it reaches the disk | Output can be read while a command still runs |
| At least 8 characters | Shorter ones would be hidden all over the output by chance |
| Only a signed-in person can save or delete them, not an API token | Code cannot allow itself more |

## Known limits
- Hiding finds exact copies only. Code can encode a value, write it to a file, or send it away. A proxy that adds keys to requests for certain sites would prevent that, and does not exist yet.
- Commands on this Mac run as you, and other programs of yours can read their environment. In a sandbox, a user's other commands can too.
- Code of webhooks gets no secrets.
