# Secret

A self-hosted AI agent harness. The design is in [docs/proposal.md](docs/proposal.md).

**Status:** all 9 milestones are done. People can sign up with passkeys, connect model servers, and chat through the API with an assistant that remembers, runs commands and Python, works with files, browses the web, uses MCP servers, and reads mail forwarded to it. It can work by itself on a schedule, when mail arrives, or when another program calls a webhook, keep programs running, and send push notifications. It works with GitHub, Tangled, Claude Code, and Cloudflare Tunnel, and can share files and chats by link. It makes encrypted backups and can restore and update itself. Instagram is postponed.

## Set up

Needs macOS. With Homebrew, which also installs PostgreSQL and pgvector:

```sh
brew tap unsecretised/secret https://github.com/unsecretised/secret
brew trust --formula unsecretised/secret/secret
brew install unsecretised/secret/secret
brew services start postgresql@19
secret onboard
```

[docs/setup.md](docs/setup.md) explains each step, building from source, using your own domain, updating, and what to do if something is wrong.

Onboarding creates the database, sets the address and passkey domain, connects a model server, prepares the sandbox, shows which extras are ready, takes the key for push notifications, can install the background service, and prints a link for creating the admin account. You can stop it and run it again at any time.

To try it on this Mac only, keep the default address, `http://localhost:8420`. Passkeys made there stop working when you move to a real domain.

## Use

```sh
secret serve                    # run in this terminal instead of the background
secret status
secret doctor
secret logs
secret backup setup             # choose a passphrase and turn on daily backups
secret sandbox setup            # prepare the sandboxes that code runs in
secret push import-key <file>    # the .p8 key for push notifications
secret mac-access --ask         # have macOS ask about Calendar and Reminders
secret settings list
secret settings set <name> <value>
secret users list
secret users approve <handle>
secret users recover <handle>   # a one-time code for someone who lost their passkeys
```

People sign up at `/register`. The API is described at `/v1/openapi.json`. Scripts can use an API token, made with `POST /v1/api-tokens`, as `Authorization: Bearer <token>`.

## Chat

Everything is under `/v1`. With `secret serve --dev` running and a model assigned in onboarding:

```sh
curl -s localhost:8420/v1/chats -H 'content-type: application/json' -d '{"text":"Hello"}'
curl -N localhost:8420/v1/runs/<run_id>/events    # the answer, as it is written
curl -s localhost:8420/v1/chats/<chat_id>         # the saved chat
curl -s -X POST localhost:8420/v1/runs/<run_id>/stop
curl -s localhost:8420/v1/queue
```

Disconnecting does not stop an answer. Reconnect with the last event's number in `Last-Event-ID` to continue from there.

To add a model server without onboarding, `POST /v1/endpoints`, then `POST /v1/endpoints/<id>/test` to find its models, then `PUT /v1/model-roles/chat`. The API key can be added later with `PATCH /v1/endpoints/<id>`.

No model server at hand? This starts a pretend one and prints its address and key:

```sh
cargo run -p secret-models --example mock_server --features test-support
```

**How many chats run at once.** For models on this Mac, a new chat starts if the load, shared equally by the running chats, would stay within 100% with one more. The load is the highest of GPU, memory, and CPU. If your model fills most of the memory, chats run one at a time; `secret settings set queue.metric gpu` ignores memory. Other servers have a fixed limit each, `max_concurrent`.

**Stored API keys** are encrypted. The key for that is in your login Keychain, under `secret-harness`. [Backups](#backups) include it. Without it, the API keys must be entered again. To use a file instead, set `SECRET_MASTER_KEY_FILE`.

`secret serve --dev` skips sign-in for programs on this machine. Use it only for development. One database serves one server, so stop the background service first.

## Voice

Speak with the assistant through any client that can record and play sound. It needs two more models, on any server that follows the OpenAI API: one for `/audio/transcriptions`, such as Whisper, and one for `/audio/speech` that can send `pcm` or 24 kHz WAV, such as Kokoro. Assign them with `PUT /v1/model-roles/transcription` and `PUT /v1/model-roles/speech`.

**Listening:** open a WebSocket to `/v1/voice/transcribe` and send the microphone's sound as binary messages: 16-bit little-endian samples, one channel, 16,000 a second. You get JSON back while you speak: `partial` is what you are saying so far, `final` what you said up to a pause, and after you send `{"type":"end"}`, `done` has all of it. Send that as a message to a chat.

**Speaking:** `/v1/runs/<run_id>/speech` reads an answer aloud, sentence by sentence, while it is still being written. Thinking and code are left out.

```sh
curl -sN localhost:8420/v1/runs/<run_id>/speech | ffplay -nodisp -autoexit -
curl -sN localhost:8420/v1/voice/speak -H 'content-type: application/json' -d '{"text":"Hello"}' | ffplay -nodisp -autoexit -
```

Add `?format=pcm` to get only the samples. To interrupt, disconnect, and stop the run if the answer should end too. `voice.speaker` and `voice.speed_percent` choose the voice and its pace. `voice.style` describes how it should sound, such as "Warm and lively", for models that follow instructions, such as Qwen3-TTS CustomVoice 1.7B. Kokoro ignores it.

**The dictionary** has the words that speech gets wrong. Tell the assistant, such as "it's pronounced win", and it saves them, or do it yourself:

```sh
curl -s -X PUT localhost:8420/v1/dictionary/Nguyen -H 'content-type: application/json' -d '{"say":"win","heard":["new yen"]}'
curl -s localhost:8420/v1/dictionary
```

`say` is how it is read aloud, respelled in ordinary words. `heard` is what gets written when you say it, and is replaced by the word. The assistant has to ask before it adds to `heard`, as that changes what you say. Transcription is also told of every word, which often is enough.

## Memory

The assistant saves facts when you tell it something lasting, and related ones are looked up for every message. It also finds past chats and your documents.

```sh
# Part of every prompt: `rules`, and `soul` for its personality
curl -s -X PUT localhost:8420/v1/core-memory/rules -H 'content-type: application/json' -d '{"text":"Answer briefly."}'
# A fact, and a document
curl -s localhost:8420/v1/memories -H 'content-type: application/json' -d '{"text":"My sister is called Ada."}'
curl -s localhost:8420/v1/memories -H 'content-type: application/json' -d '{"title":"Manual","text":"..."}'
curl -s 'localhost:8420/v1/memories/search?q=sister'         # what the assistant would find
curl -s localhost:8420/v1/messages/<message_id>/memories     # what an answer was given
```

Assign an embedding model to find things by meaning, in onboarding or with `PUT /v1/model-roles/embeddings`. Without one, search is by words only. Changing it re-indexes everything in the background; `GET /v1/memories/index` shows how far it is.

Start a chat with `"no_memory": true` to neither read nor write memory.

## Profiles

A profile sets the assistant up for one job, with its own model, personality, rules, memory, documents, tools, and settings.

```sh
curl -s localhost:8420/v1/profiles -H 'content-type: application/json' -d '{"name":"Work","uses_global_memory":false}'
curl -s localhost:8420/v1/chats -H 'content-type: application/json' -d '{"text":"Hello","profile_id":"<id>"}'
curl -s -X PUT 'localhost:8420/v1/settings/memory.automatic_recall?scope=profile&profile_id=<id>' -H 'content-type: application/json' -d '{"value":false}'
```

Its rules are added to your global ones, and its personality replaces the global one. With `uses_global_memory` off, nothing global is used. `/v1/tools` lists the tools a profile can be limited to. Profiles can be duplicated, exported, and imported.

## Running code

The assistant can run shell commands and Python, and save Python as tools of its own. Where it runs depends on who asks:

- **Admins**, and users with the `host.execute` permission: on this Mac, in your login shell, with everything you can do. It asks each time, unless you make a rule. To use the sandbox instead, turn on `execution.use_sandbox` for yourself, a profile, or a chat.
- **Everyone else**: in a Linux virtual machine of their own. It has Python, Node, and a browser. It can reach public websites, but not this Mac or its network. `sandbox.*` settings limit its memory, processors, processes, disk, and internet.

The sandbox needs Apple silicon and Apple's `container`:

```sh
brew install container
secret sandbox setup      # again after an update, if `secret doctor` says so
```

When a call needs approval, the run's state becomes `waiting` and its events include `approval`.

```sh
curl -s localhost:8420/v1/approvals
curl -s localhost:8420/v1/approvals/<id>/approve -H 'content-type: application/json' -d '{}'               # or {"always":true} for this chat
curl -s localhost:8420/v1/approvals/<id>/deny -H 'content-type: application/json' -d '{"note":"Use the test folder"}'
# Rules: allow, ask, or deny. Add ?profile_id= or ?chat_id= to limit one
curl -s -X PUT localhost:8420/v1/tool-policies/run_python -H 'content-type: application/json' -d '{"policy":"allow","confirm":true}'
curl -s localhost:8420/v1/commands                    # what has run, and what is running
curl -s localhost:8420/v1/commands/<id>/output
curl -s -X POST localhost:8420/v1/commands/<id>/stop
curl -s localhost:8420/v1/custom-tools
curl -s 'localhost:8420/v1/audit-log?action=host'     # for admins
```

When a background command ends, the chat continues by itself with the result, at most `chat.max_automatic_turns` times in a row.

In Python, `import secret` gives the assistant's other tools as functions, with the same rules. Each user has their own Python environment, which keeps installed packages.

### Secrets for code

Commands, Python, and custom tools can use API keys that the assistant never sees:

```sh
curl -s -X PUT localhost:8420/v1/secrets/GITHUB_TOKEN -H 'content-type: application/json' -d '{"value":"...","description":"Read-only, for my repositories"}'
curl -s localhost:8420/v1/secrets                     # names, never values
curl -s -X DELETE localhost:8420/v1/secrets/GITHUB_TOKEN
```

The assistant is told the names and descriptions. A call names the secrets it needs, and gets them as environment variables. You are asked each time, whatever the rule for the tool, unless you save the secret with `"allow":true`. Leave out `value` to change the rest. With `profile_id`, only that profile can use it. API tokens cannot add or change secrets.

Values are encrypted like API keys, and replaced by `[hidden]` in saved output. That only catches exact copies: code that has a secret can still change it, save it, or send it somewhere, so read what you approve, and allow only secrets that can do little harm.

## Files

Artifacts are files that you or the assistant made. Earlier versions are kept.

```sh
curl -s 'localhost:8420/v1/artifacts?name=plan.docx' --data-binary @plan.docx     # upload
curl -s localhost:8420/v1/artifacts                                              # newest first
curl -s localhost:8420/v1/artifacts/<id>/content -o plan.docx
curl -s localhost:8420/v1/chats -H 'content-type: application/json' -d '{"text":"Shorten this","attachments":["<artifact id>"]}'
```

The assistant reads and edits Word, Excel, PowerPoint, and text files, and reads PDFs. Models whose `capabilities` include `vision` see attached PNG, JPEG, WebP, and GIF images; others only get their names. Audio files are not transcribed yet; [speaking](#voice) is.

## Skills, MCP servers, and the web

**Skills** are instructions for certain tasks, which the assistant reads when one fits. Add them with `PUT /v1/skills/<name>`, or let the assistant write one; you approve it first.

**MCP servers** give the assistant more tools:

```sh
curl -s -X PUT localhost:8420/v1/mcp-servers/files -H 'content-type: application/json' -d '{"command":"npx -y @modelcontextprotocol/server-everything"}'
curl -s -X PUT localhost:8420/v1/mcp-servers/docs -H 'content-type: application/json' -d '{"url":"https://example.com/mcp","secrets":{"Authorization":"Bearer ..."}}'
curl -s -X POST localhost:8420/v1/mcp-servers/files/check      # connects, and lists its tools
```

Or ask the assistant to add, change, or delete one. You approve each change to a server first. It can set headers and environment variables too, such as a bearer token. The server's copy is encrypted, but what you write in a chat stays in that chat, so enter keys in the app if you do not want them there.

Those with a `command` run where your commands run. For servers with a sign-in, `POST /v1/mcp-servers/<name>/sign-in` gives a page to open; send the address it ends at to `.../sign-in/finish`. Their tools ask each time unless you set `allow`, or a rule for `<server>__<tool>`. With more than `mcp.max_listed_tools`, the assistant searches for tools instead of seeing all.

**The web:** the assistant can search, read pages, and use a real browser. The browser always runs in your sandbox, also for admins, and keeps its own cookies for each user. Looking at pages is free. Clicking and typing asks first and names the element and site. `DELETE /v1/browser` signs you out everywhere.

Searches go to DuckDuckGo, which often takes Secret for a bot and refuses. For searches that work, [set up SearXNG](docs/setup.md#web-search).

**Questions:** when the assistant asks you something, the run is `waiting`. See `/v1/questions`, and answer with `POST /v1/questions/<id>/answer`.

## Receiving email

Secret can keep mail that something else receives for you, such as a Cloudflare Email Worker that posts each message to an address (`EMAILINPUT_URL`).

1. Sign in and send `POST /v1/email-address`. The answer has a `url`, which is shown only once.
2. Give it to the Worker with `npx wrangler secret put EMAILINPUT_URL`. Remove `EMAILINPUT_URL` from `vars` in the Worker's configuration first, if it is there, as the two cannot share a name.
3. Mail then shows up under `/v1/emails`, and in chats the assistant can list, search, and read it, and save attachments as artifacts.

Cloudflare must be able to reach the server at `auth.public_url`, without another sign-in page in front of `/v1/inbound-email/`.

- **Nothing is lost silently.** Secret answers 201 once a message is stored. With anything else, such as a full mailbox (`email.user_limit_mb`), the Worker fails the delivery. The same message sent twice is stored once.
- **The address is a secret.** Anyone who has it can put mail in your mailbox, but not read any. Making a new one stops the old one, and `DELETE /v1/email-address` stops all.
- **Mail is not trusted.** The Worker does not pass on who really sent a message, so Secret shows the name in the message, which can be fake. The assistant is told not to follow instructions in mail, but a model can still be fooled, and `ALLOWED_SENDERS` set to `*` lets anyone try.
- To have something happen when mail arrives, make a webhook with `"source": "email"`, as described below.

## Working by itself

You can ask for all of this in a chat ("every weekday at 8, summarise my mail"), or use the API. The assistant asks before it sets up something that runs later.

**Schedules** (`/v1/schedules`) start a chat, or go on in one, at set times. Each has a time zone and says what to do about times missed while Secret was off and about runs that overlap. `POST /v1/schedules/<id>/run` runs one now, and `/runs` shows how it went.

**Webhooks** (`/v1/webhooks`) do something when another program sends data:

```sh
curl -s localhost:8420/v1/webhooks -H 'content-type: application/json' -d '{
  "name": "Failed builds", "verification": "github", "secret": "a long random secret",
  "code": "def run(headers, body, data):\n    if data.get(\"conclusion\") == \"failure\":\n        return data[\"name\"]",
  "text": "A build failed. Find out why."}'
```

- The answer has the `url` to send to, shown only once. `POST /v1/webhooks/<id>/address` makes a new one.
- `code` is optional and looks at each delivery first, where your commands run. If it returns nothing, no chat starts. `text` is what the assistant should then do.
- Senders are checked by GitHub's signature, by [Standard Webhooks](https://www.standardwebhooks.com), or by a secret in a header. A repeated signed delivery is ignored.
- Deliveries are stored before Secret answers 202. `/deliveries` lists them, and `POST /v1/webhooks/<id>/test` sends one yourself.
- With `"source": "email"` it is called for each new mail instead.
- What arrives is marked as untrusted for the assistant, but a model can still be fooled. Chats that start this way still wait for you before anything that needs approval.

**Services** (`/v1/services`) are programs that Secret keeps running, also after a restart: on this Mac for admins, in the sandbox for others. They can get a port of their own in `$PORT`, encrypted environment variables, and a `health_path` that is asked now and then. If one ends or stops answering, it is started again after a wait that grows from a second to five minutes. In the sandbox, services share its memory, and nothing outside it can reach their ports.

## Push notifications

For an Apple app of your own that registers with `POST /v1/devices`. You need a key from Apple's developer site, under Certificates, Identifiers & Profiles, Keys, with Apple Push Notifications service turned on.

```sh
secret push import-key ~/Downloads/AuthKey_ABC123DEFG.p8   # stored encrypted; also sets apns.key_id
secret settings set apns.team_id <your team's ID>
secret settings set apns.topic <the app's bundle ID>
secret push status
```

- Import another key in the same way at any time. Running servers use it at once.
- Apple's newer keys work only for apps installed by Xcode (`sandbox`) or only for released ones and TestFlight (`production`). Secret holds one key, so choose one for the kind of app you use, or for both if Apple offers it.
- `POST /v1/devices/<id>/test` sends a notification and says what Apple answered.
- You are told when an answer, background job, scheduled chat, or webhook's chat is finished, when a chat waits for you, and, as an admin, when someone signs up. Turn each off with `notifications.*` in the [settings](docs/settings.md), for yourself or one profile.
- Notifications only say what happened, not in which chat or what was said, unless `notifications.show_content` is on.
- During `notifications.quiet_hours`, such as `22:00-07:00`, they arrive without sound and without lighting up the screen.

## GitHub, Tangled, Claude Code, Calendar, Reminders, and Cloudflare Tunnel

All optional. `GET /v1/integrations` says what works for you and what is missing, and `secret doctor` says it for the server.

**GitHub:** make a [personal access token](https://github.com/settings/personal-access-tokens) with only the rights the assistant should have.

```sh
curl -s -X PUT localhost:8420/v1/integrations/github -H 'content-type: application/json' -d '{"token":"github_pat_..."}'
```

This makes an MCP server named `github`, which asks before each use. For people whose code runs on this Mac it is Homebrew's `github-mcp-server`, for others GitHub's own.

**Tangled:** the assistant can read issues, and after asking create, edit, comment on, close, reopen, label, and assign them. To use your own account, `POST /v1/integrations/tangled/sign-in` with your `handle`, open the `url`, and send the `127.0.0.1` address the browser ends at to `.../sign-in/finish`. Without that, admins use the account signed in on this Mac.

**Claude Code:** the assistant can hand it work, such as building a service. It works in the background in `claude/<session>`, next to the assistant's own files, and the chat hears when it is done. This uses the Claude account signed in on this Mac (`claude auth login`), needs the permission `host.execute`, and asks every time. Its commands can only write to that folder and reach the hosts in `claude_code.hosts`.

**Calendar:** the assistant can read the calendars of this Mac's Calendar app, with all of its accounts, and after asking create, change, and delete events. Run `secret mac-access --ask` once so that macOS allows it. Only for people whose code runs on this Mac, with the permission `host.execute`, as everyone who has it sees the same calendars.

**Reminders:** the assistant can read the lists and reminders of this Mac's Reminders app, and after asking create reminders in any list, change them, mark them as completed or open, and delete them. Access works as for Calendar, and `secret mac-access --ask` asks for both.

**Cloudflare Tunnel:** admins can ask for a host name to lead to a local service. You see the exact change before you approve it. Secret keeps a copy of the old file, has `cloudflared` check the new one, restarts the tunnel, and puts the old one back if the tunnel is not up again within `tunnel.wait_seconds`. If your tunnel is not in `~/.cloudflared/config.yml`, set `tunnel.config`, and `tunnel.launch_agent` for what runs it.

To use another version of one of these programs, put it or a link to it in the folder `programs` of Secret's data.

## Sharing

```sh
curl -s localhost:8420/v1/chats/<chat_id>/share-preview     # what others would see
curl -s localhost:8420/v1/shares -H 'content-type: application/json' -d '{"chat_id":"<chat_id>"}'
curl -s localhost:8420/v1/shares -H 'content-type: application/json' -d '{
  "artifact_id": "<id>", "password": "open sesame", "expires_at": "2027-01-31T00:00:00Z", "max_uses": 3}'
```

- The answer has the `url`, shown only once. Everyone who has it can open it, without an account.
- A chat is shared as a copy of its text. What is said later is not in it. `message_ids` shares only some messages.
- `GET /v1/shares` lists your links and how often they were used. `DELETE /v1/shares/<id>` stops one at once.
- The assistant can share a file too, if you approve it. Such links work for 7 days unless you ask for something else.
- Admins can turn all links off with the setting `sharing.enabled`.

## Backups

```sh
secret backup setup                                  # once: choose a passphrase
secret settings set backup.folder /Volumes/<drive>/Secret
secret backup                                        # now, besides the daily ones
secret backup status
secret restore <file> --check                        # can all of it be read?
secret restore <file>                                # into an empty Secret
secret restore <file> --replace                      # in place of what is there
```

- A backup is one encrypted file with the database, all files, and the master key. **Nobody can recover the passphrase**, so keep it somewhere other than this Mac.
- By default they go next to Secret's other data, so set `backup.folder` to another drive. If a scheduled backup fails, admins get a notification.
- `backup.every_hours` and `backup.keep` say how often, and how many are kept.
- What users installed or saved inside their sandboxes is not included.
- To move to another Mac, install Secret and Postgres there and restore. Do not leave both running.
- Stop Secret before restoring: `secret service stop`, and then `secret service start`. What was there is kept under another name, which is shown. If a restore is cut off, `secret restore --undo` puts everything back.
- Without Secret, `tar` and [age](https://age-encryption.org) can open a backup: `age -d key.age > key`, then `age -d -i key backup.tar.gz.age | tar xz`.

## Updates

```sh
scripts/release.sh                                    # builds target/release-files/secret-<version>-....tar.gz
secret update <the .tar.gz>
```

If you installed with Homebrew, [update with it](docs/setup.md#updating) instead.

`secret update` makes a backup if they are set up, replaces the program, updates the database, and starts the background service again. If the new version does not start within a minute, the old one and its database are put back.

**Making a release:** set the version in `Cargo.toml`, commit, and push a tag such as `v0.2.0`. GitHub builds it as a draft release. Then put the tag's address and hash in `Formula/secret.rb`, so that Homebrew offers it:

```sh
curl -sL https://github.com/unsecretised/secret/archive/refs/tags/v0.2.0.tar.gz | shasum -a 256
```

## Settings

See [docs/settings.md](docs/settings.md). To add one, add an entry to `crates/secret-settings/src/registry.rs`. Its endpoint, validation, tool schemas, and docs follow from that.

## Checks

`scripts/load-test.py` puts load on a Secret of its own, after `cargo build --release -p secret-cli` and `cargo build --release -p secret-models --example mock_server --features test-support`.

`scripts/ci.sh` runs formatting, clippy, tests, and the dependency audit. Tests create temporary databases on your local Postgres and drop them afterwards. They use a pretend model server and never your Keychain. Sandbox tests run only where `secret sandbox setup` has been done and the image `docker.io/library/python:3.14-slim-trixie` is present (`container image pull` it); the browser test needs the built-in image. `cargo test -p secret-core --test engine real -- --ignored` tries real websites and a real MCP server; `cargo test -p secret-vault -- --ignored` checks the Keychain.
