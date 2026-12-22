# 0005: Running code

Date: 2026-12-22

| Choice | Reason |
|---|---|
| Sandboxes are virtual machines, one for each user, through Apple's `container` | The owner's choice. A user's code does not share a kernel with the Mac or with other users |
| A sandbox has no network interface | There is nothing to misconfigure. Its only way out is the channel that starts its commands, and Secret decides what goes through |
| Internet access goes through a proxy inside Secret that connects only to public addresses | Sandboxed code cannot reach this Mac, its database, the local network, or Tailscale. The address that was checked is the one connected to, so a name cannot change in between. Mail ports are blocked |
| Nothing of this Mac is shared with a sandbox, and its system is read-only without privileges | Code and the SDK are sent through the channel instead of a shared folder |
| If the sandbox does not work, code is refused | It never falls back to this Mac |
| The same small Python program runs commands in both places | One protocol to test. When Secret stops, crashes, or forgets a command, the program's input closes and it kills what it started |
| Commands on this Mac use the login shell of the user the server runs as, and none of the server's own variables | The spec asks for the default shell. The server's variables can hold database passwords |
| Where code runs depends on the `host.execute` permission and `execution.use_sandbox` | Admins have the permission. The assistant cannot choose the place |
| A run keeps the permissions of whoever started it, and never has more than the user has now | A script with a limited API token must not get its user's full rights through a chat |
| A run that needs approval is saved, leaves the queue, and is resumed later | It can wait for days and across restarts without holding a place |
| No call of a round runs before all of them are decided | They may depend on each other |
| An approval holds for the exact arguments, place, and version of a custom tool | Otherwise something could be swapped between showing and running |
| Only a person who signed in can approve or make rules, not an API token | Code that finds a token cannot approve itself |
| Security settings are asked about every time, whatever the rules | The spec requires it |
| Code can use the assistant's other tools, but none that run code or need approval | Nobody is there to approve, and code could otherwise start more code without end |
| A background command's result is a message of its own kind, a notice | It is not the user's words: it is not searched, remembered, or editable as such |
| After `chat.max_automatic_turns`, results wait until the user says something | Nothing is lost, and a chat cannot go on by itself forever |
| Commands are never run again after a restart | They are marked interrupted, and the chat is told |
| A user's sandbox disk is deleted only on request or with the user | A server started with the wrong database must not delete files |

## Tested
`crates/secret-exec/tests/run.rs` tries to leave a real sandbox: this Mac's files and environment, its services by several names and addresses, other users' files, the system, more processes, memory, and disk than allowed, and outliving a stop. These tests are skipped where `container` is not set up, which includes CI; set `SECRET_TEST_SANDBOX=1` to fail instead.

## Known limits
- Code on this Mac has all the rights of the user the server runs as. It could read Secret's own files, including its database address. Approve it as you would run it yourself, or turn on `execution.use_sandbox`.
- Killing on this Mac reaches the command's process group. A program that deliberately leaves it survives. In a sandbox nothing does.
- `sandbox.disk_gb` applies when a disk is made. To resize one, erase it.
- Programs that ignore proxy settings have no internet in a sandbox. There is no DNS either.
- Python starts from the `python3` in the path. On this Mac that may be Apple's 3.9.
- Suspending or deleting a user with the command line does not stop what is already running. The API does.
- macOS ties Calendar and Reminders access to the exact program, so a newly built `secret` has to ask again unless it is signed with a developer certificate.
