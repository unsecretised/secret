# Setting up Secret

This takes you from nothing to a first chat. For what Secret can do after that, see the [README](../README.md).

## What you need

| | Needed for |
|---|---|
| A Mac | The background service and the Keychain. The sandbox also needs Apple silicon and macOS 26 |
| [Homebrew](https://brew.sh) | Installing the rest |
| PostgreSQL with pgvector | All data. The Homebrew formula installs both |
| A model server that follows the OpenAI API | Answers. It can run on this Mac or elsewhere, and can be added later |
| Apple's command line tools (`xcode-select --install`) | `/usr/bin/python3`, for Python that runs on this Mac |

## 1. Install

### With Homebrew

```sh
brew tap unsecretised/secret https://github.com/unsecretised/secret
brew trust --formula unsecretised/secret/secret     # Homebrew asks this for taps that are not its own
brew install unsecretised/secret/secret
```

This compiles Secret, which takes some minutes.

### From source

Needs a current stable Rust, from [rustup](https://rustup.rs).

```sh
brew install postgresql@19 pgvector
git clone https://github.com/unsecretised/secret.git
cd secret
cargo install --locked --path crates/secret-cli
```

This puts `secret` in `~/.cargo/bin`. Use one way or the other: with both, your shell may run another version than the background service does.

## 2. Start Postgres

```sh
brew services start postgresql@19
```

If you already run another Postgres, use that one, with pgvector installed for its version.

Homebrew's Postgres lets every program on this Mac connect as any role, without a password. If other people use this Mac, change that in `pg_hba.conf` first. Secret then makes passwords for its own roles.

## 3. Run the guided setup

```sh
secret onboard
```

Enter goes on, Tab moves between fields, Space changes a choice, Ctrl+B goes back, and Esc leaves. You can stop at any point and run it again.

1. **Database.** Creates the database `secret` and its two roles. The suggested admin URL, `postgres://localhost/postgres`, is right for Homebrew's Postgres. For another one, give an account that is a superuser, as adding pgvector needs that.
2. **Address.** Where people reach Secret. Keep `http://localhost:8420` to use it on this Mac only. Choose the passkey domain carefully: changing it later stops every existing passkey from working. See [your own domain](#your-own-domain).
3. **Models.** The model server's address, usually ending in `/v1`, and its API key if it has one. Then choose which model chats. The others are optional: a small one for titles, one for finding memories by meaning, and one for ranking them. Ctrl+N skips this step.
4. **Code.** Whether to set up the sandbox, which needs `brew install container` first. Without it, only people who may use this Mac can have the assistant run code. Ctrl+N skips this step.
5. **Extras.** Push notifications, for an Apple app of your own. Ctrl+N skips this step.
6. **Service.** Runs Secret in the background and starts it when you log in. S skips this, and then `secret serve` runs it in a terminal.
7. **Admin account.** Shows a link. Open it in a browser and create your passkey. It works once, for 24 hours. `secret setup-code` prints a new one.

## 4. Check it

```sh
secret status     # is the server ready?
secret doctor     # does this Mac have everything?
```

Only what `doctor` lists under "Required" has to be `ok`.

## 5. Turn on backups

```sh
secret backup setup
secret settings set backup.folder /Volumes/<drive>/Secret
```

Keep the passphrase somewhere other than this Mac, as nobody can recover it. More under [Backups](../README.md#backups).

## Your own domain

Passkeys need HTTPS on any address other than `localhost`. One way is a [Cloudflare Tunnel](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/) that leads your host name to `http://localhost:8420`.

1. Set up the tunnel, so that `https://secret.example.com` reaches this Mac.
2. In `secret onboard`, set the public URL to that address, and "Behind Cloudflare Tunnel" to yes. Rate limits then apply to each visitor, not to the tunnel.
3. Create the admin account at the new address. Passkeys made at `localhost` do not work there; `secret users recover <handle>` gives a code for making a new one.

Others sign up at `/register`, and you let them in with `secret users approve <handle>`.

## Web search

Without this, searches go to DuckDuckGo, which often asks for a captcha instead of answering. [SearXNG](https://docs.searxng.org) is a search server that you run yourself. It asks several search engines, so it still works when one of them refuses. With Docker:

```sh
mkdir -p ~/searxng
cat > ~/searxng/settings.yml <<EOF
use_default_settings: true
server:
  secret_key: "$(openssl rand -hex 32)"
search:
  formats: [html, json]
EOF
docker run -d --name searxng --restart unless-stopped -p 127.0.0.1:8888:8080 -v ~/searxng:/etc/searxng docker.io/searxng/searxng:latest
secret settings set web.searxng_url http://localhost:8888 --yes
```

Secret needs `json` in that list, which SearXNG leaves out by default. Any other SearXNG server that allows it works too, but it sees everyone's searches.

## Without the guided setup

For scripts:

```sh
secret init-db --admin-url postgres://localhost/postgres
secret settings set auth.public_url https://secret.example.com --yes
secret settings set auth.passkey_domain secret.example.com --yes
secret service install
secret setup-code     # prints the link for the admin account
```

## Updating

With Homebrew:

```sh
secret backup
brew upgrade unsecretised/secret/secret
secret service stop
secret migrate
secret service install     # the new version is in another folder
```

Do all of it at once: Homebrew removes the old version, which the service still points to until the last command. Do not use `secret update`, which would change files that belong to Homebrew.

From source, `git pull`, `cargo build --release -p secret-cli`, and then `secret update target/release/secret`. It goes back to the old version if the new one does not start.

## Removing it

```sh
secret service uninstall
brew uninstall secret     # or: cargo uninstall secret-cli
```

This keeps your data: the Postgres database `secret`, the folder `~/Library/Application Support/Secret`, and the key `secret-harness` in your login Keychain. Without that key, the API keys stored in the database cannot be read.

## If something is wrong

| What you see | What to do |
|---|---|
| Anything unclear | `secret doctor`, and `secret logs` for the background service |
| "could not connect to Postgres" | `brew services start postgresql@19` |
| "pgvector is missing" | `brew install pgvector`, and check that it supports your version of Postgres |
| "migration(s) pending" | `secret migrate`, then `secret service start` |
| "could not listen on ... port 8420" | Something else uses the port: `secret settings set server.port <port>`. Change `auth.public_url` to match |
| The setup link has expired | `secret setup-code` |
| Someone lost their passkeys | `secret users recover <handle>` |
| "DuckDuckGo wants proof of a human visitor" | [Set up SearXNG](#web-search) |
| The sandbox is not ready | `brew install container`, then `secret sandbox setup` |
