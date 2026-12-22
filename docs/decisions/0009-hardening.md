# 0009: Hardening

Date: 2026-12-22

| Choice | Reason |
|---|---|
| A backup is one file: a tar with `key.age` and `backup.tar.gz.age` | It can be opened without Secret, with `tar` and [age](https://age-encryption.org) |
| Each passphrase makes a key pair. The server keeps the public half, and the other only encrypted with the passphrase | Scheduled backups need no passphrase, and the server cannot read its own backups |
| age's post-quantum keys (`age::pq`) | age recommends them for new keys, and a backup may be kept for decades |
| The master key is in the backup | Without it, stored keys and passwords would be lost. The owner decided this |
| Files are saved, then the database, then files that are new since | Whatever the database knows of is there, though both are in use |
| Postgres's own `pg_dump` and `pg_restore` | They give everything as it was at one moment, and also read older versions |
| A restore reads the whole backup first, fills a new database, tests the master key, and only then swaps names | A damaged backup or a wrong passphrase changes nothing |
| What was there is renamed, not deleted, and each step is noted in a file | A restore that is cut off anywhere can be taken back with `secret restore --undo` |
| `secret update` takes a file | There is no place to download from yet. A release's `.sha256` is checked if it is there |
| An update copies the database first if it has to change it | Old programs cannot use a newer database, so going back needs the old one |
| The claim that only one server uses a database is made again after an outage | It ends with its connection. Before, a second server could have started unnoticed |
| Our own loop accepts connections, not `axum::serve` | That one has no time limit for clients that say nothing |
| The server raises its limit of open files | macOS gives background services 256, which 100 people reading along used up |

## Found and fixed
- A chat that was started just as Postgres went away kept its place in the queue until the next restart. A command that ended then counted as running.
- A change of the tunnel that was cut off is now finished, or taken back, at the next start.
- Code that takes over the connection between a sandbox and Secret could start any number of tool calls (19,032 in a test) or connections at once. Now 256.
- A command could not be stopped while a server it talks to took no data.
- The API's description had no request bodies.
- A `secret` command whose output is cut off, as with `| head`, crashed.

## Tested
- **Backups:** each table and file is the same after restoring into an empty setup. Damaged, cut off, and foreign files, a wrong passphrase, a running server, and a restore cut off after each of its steps change nothing.
- **Recovery:** killed during an answer, a command, and a backup; Postgres gone for six seconds; a full disk; a missing master key.
- **Other people's data:** every route in the API's description is asked for things of another user, by ID in the address, query, and body, as a user and as an admin. The answer must be the same as for things that nobody has. New routes are covered by themselves.
- **Load** (`scripts/load-test.py`, 100 answers at once for 20 people, on the owner's Mac): other requests half under 1 ms, 99% under 28 ms; 124 MB of memory, the same after 25 and 50 seconds; at most 18 database connections; 1,500 silent connections made no difference.
- **For real:** the background service, a backup, a restore, an update, and an update that does not start, with a release build and a database of its own.

This was a review by the assistant that wrote Secret, not an independent audit.

## Known limits
- What users installed or saved inside their sandboxes is not in backups. Neither are Python packages for code on this Mac, which are installed again when needed.
- A file that changes while it is saved may be saved half old and half new. Files shared or made as artifacts never change, so this is only about the assistant's working folders.
- Whoever has a backup can try passphrases on it for as long as they like. Choose a long one.
- Text from web pages, mail, and webhooks is marked as information, not instructions, but a model can still be fooled. Without asking, it could then change its memory, or put something it knows into the address of a page it reads. Anything that runs on this Mac, shares, or changes security asks first. To be stricter, set the rule for `read_page` and others to `ask`.
- One user's sandbox and working folder are the same in all of their profiles.
- An update that does not start is noticed after a minute.
- Releases are signed for other Macs only with an Apple developer account; see `scripts/release.sh`. The GitHub workflows have never run, as there is no repository on GitHub yet.
