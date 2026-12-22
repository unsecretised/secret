# 0007: Automation

Date: 2026-12-22

| Choice | Reason |
|---|---|
| Schedules, webhooks, and mail all start chats in the same way, with a key that is used once | A crash between two steps cannot start the same chat twice |
| What arrives is a marked notice next to the user's own instruction | The assistant can tell what the user wants from what a stranger sent |
| Whatever runs later has the rights its owner had when setting it up, and still has now | Neither a leaked token nor a lost permission gives more than it should |
| A webhook's address holds a random secret, of which only a hash is kept | It works with senders that cannot sign. It is left out of logs |
| Signatures: GitHub's, Standard Webhooks, and a secret in a header | They cover GitHub, many hosted services, and GitLab. The assistant cannot weaken a check, as only people set these up |
| Deliveries are stored, answered with 202, and handled afterwards, one at a time for each webhook | Senders give up after seconds, and order matters to handlers |
| A webhook's code that was cut off by a restart is not run again | It may have taken effect in part |
| Services are commands with a supervisor inside Secret, not launchd jobs | The same rules, limits, and logs as for other commands, and they work in the sandbox |
| A service's log keeps its newest output | For other commands the start matters more |
| Health is asked from where the service runs | Nothing reaches into a sandbox from outside, and that stays so |
| Notifications are written in the same transaction as what they are about | None is lost, and none is sent for something that did not happen |
| About 200 lines of our own for APNs, with `p256` and `reqwest` | `a2` was last released in May 2024, and `apns-h2` has few users. Only one kind of request is needed |
| The key is encrypted with the master key and never shown | It can sign notifications for the whole app |
| Quiet hours make notifications passive instead of holding them back | Nothing disturbs, and nothing is late or arrives all at once in the morning |
| A device belongs to the session that added it | Signing out or ending a session stops its notifications |

Fixed on the way:
- The end of what a program printed could be lost when it ended at once.
- A missing master key was only noticed if a model server's API key was stored. Now it is for every kind of stored secret, and no new key is made that would hide the loss.
- Tests running side by side could use up all of Postgres's connections, also for other programs on it. Now at most eight test databases exist at once.
- Build files grew to 96 GB. Debug information is now limited to line numbers.

## Tested
- GitHub's and Standard Webhooks' published signature examples. No delivery from GitHub itself.
- Services on this Mac and in a sandbox: crashes, bad health, restart of Secret, suspended user.
- Apple's servers, sandbox and production, with a made-up key: both answered over HTTP/2 and refused it as they should. Everything else ran against a pretend server. **No notification has reached a real device yet**, as that needs the owner's key and app.

## Known limits
- One APNs key at a time, though Apple now makes keys for only one environment.
- Every finished answer is told, also if you are looking at it on another device. The app decides whether to show it while it is open.
- Services in a sandbox share its memory and processors; there are no limits for each. On the Mac there are none, as for other commands.
- A service's port on this Mac can be reached by every program on it. A program that is not from Secret can take the port while the service is stopped.
- Deliveries without a signature cannot be told apart, so repeats of those are handled again.

Not built: sub-agents, and setting up push in `secret onboard`, which comes with the other integrations in milestone 8.
