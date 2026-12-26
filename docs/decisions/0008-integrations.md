# 0008: Integrations and sharing

Date: 2026-12-22

| Choice | Reason |
|---|---|
| A shared chat is a copy of its visible text, without thinking, tools, files, or automatic messages | Nothing said later, and nothing the user did not see, can leak. `share-preview` shows it first |
| A shared file is one version, always sent as a download with `sandbox` and `default-src 'none'` | An uploaded page can never run on Secret's own domain |
| Only a hash of a link's secret is kept, and links are left out of logs | Reading the database or the logs does not open a link |
| Files, and links with a password or a limit, need a press of a button | Apps that preview links would otherwise use them up |
| Passwords use Argon2id, two at a time, with the stricter rate limit for attempts | Guessing is slow and cannot exhaust memory |
| The page has no scripts. Pictures in shared text become links | Opening it tells nobody else |
| Programs of others are started directly with fixed arguments, never through a shell, and with few variables | What a model writes stays text, and the server's own variables stay private |
| GitHub is an ordinary MCP server that Secret sets up: `github-mcp-server` for people whose code runs on this Mac, GitHub's own server for others | One set of rules, approvals, and encryption for all MCP servers |
| Each Tangled account lives in a folder of its own, which the program takes for the home folder | It has no other way to keep people apart |
| Secret passes on the end of Tangled's browser sign-in itself, only to a port that this sign-in listens on | The program cannot take the address without a terminal. Otherwise people could make Secret call any port |
| Claude Code needs the right to run code on this Mac (`host.execute`) and asks every time | Its makers say that its sandbox is no security boundary. This is admin only unless granted, as decided |
| It runs with `--restricted`, its sandbox on, no way around it, the home folder and Secret's data unreadable, and a list of hosts | A mistake or a trick in what it reads stays in its own folder |
| It cannot use the chat's tools | What it builds must not act for the user |
| Calendars are read and changed through macOS's EventKit, with a fixed script, only for people whose code runs on this Mac | It covers every account in the Calendar app without a sign-in of its own. They belong to the Mac's owner |
| A change of an event names its title and start besides its id, and all must still match | The approval shows which event it is, and nothing else can be changed |
| Reminders work the same way. A change names the title and due date besides the id | A reminder that repeats keeps its id when it moves on to its next date |
| A change to the tunnel replaces text in the version that was read, and only rules can change | What is approved is exactly what happens |
| The tunnel is changed in a task of its own | Stopping the chat cannot leave it half done |
| Programs are looked at when Secret starts, every hour, and with `GET /v1/integrations`. Tools of those that do not work are not offered | The assistant does not try what cannot work, and the reason is in the log and in `secret doctor` |

## Tested
- Share links from end to end, including text that tries to become HTML.
- Claude Code itself, three small requests: it could not read the home folder or files next to its own, write outside, or reach a host not on the list. It could commit to Git and run Python.
- Tangled itself: reading public issues, and beginning a sign-in. **Nobody has finished a sign-in or changed a real issue with it**, as that needs an account.
- GitHub's two servers with a made-up token: one listed its tools, the other refused it. **No real token has been used.**
- The tunnel only with a pretend `cloudflared`, `launchctl`, and health address: a good change, a rejected one, and one that is undone after the chat was stopped. **The real tunnel was never touched.**

## Known limits
- If Secret crashes in the seconds between a change of the tunnel and its check, this is settled at the next start (see 0009).
- Only a tunnel that runs as a launch agent of this user, with its configuration in a file, can be changed.
- Tangled keeps its sign-in in a file that only this Mac's user can read, not encrypted by Secret.
- Tangled issues cannot be deleted, and nothing can be attached.
- Claude Code keeps its own record of sessions in `~/.claude`, as always. Its folders stay until their user deletes them.
- A shared chat is shown as it was. Share it again to include more.

Not built: Instagram, which the owner postponed, and with it the transcription of uploaded audio; sub-agents; Secret as an MCP server for others.
