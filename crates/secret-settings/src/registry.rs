use std::net::IpAddr;

use secret_types::Scope;
use serde::Serialize;
use serde_json::{Value, json};
use url::Url;

/// The type of a setting's value.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Bool,
    Int {
        min: i64,
        max: i64,
    },
    Choice(&'static [&'static str]),
    IpAddress,
    /// `https://host[:port]`, or `http://localhost[:port]`.
    Origin,
    /// Any `http` or `https` address, maybe with a path, or empty if not set.
    Server,
    /// A bare host name.
    Domain,
    /// A container image, such as `docker.io/library/python:3.14`.
    Image,
    /// A name like `Europe/Berlin`, or `system`.
    TimeZone,
    /// Hours of the day, like `22:00-07:00`, or empty.
    Hours,
    /// Apple app IDs: a team ID, a dot, and a bundle ID.
    AppleAppIds,
    /// A key ID or team ID, or empty if not set.
    AppleId,
    /// A bundle ID, or empty if not set.
    BundleId,
    /// An absolute path, or one that starts with `~/`.
    Path,
    /// Host names, maybe with `*.` in front.
    Hosts,
    /// What a server calls one of its voices, or empty.
    Voice,
    /// How something should sound, in words, or empty.
    Style,
}

/// What a `general.time_zone` stands for.
pub fn time_zone_name(value: &Value) -> String {
    match value.as_str() {
        None | Some("system") => {
            let own = jiff::tz::TimeZone::system();
            own.iana_name().unwrap_or("UTC").to_owned()
        }
        Some(name) => name.to_owned(),
    }
}

/// The first and the last minute, counted from midnight.
fn hours(text: &str) -> Option<(i64, i64)> {
    let minute = |t: &str| {
        let (h, m) = t.split_once(':')?;
        let two = |s: &str| s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit());
        let (h, m): (i64, i64) = match two(h) && two(m) {
            true => (h.parse().ok()?, m.parse().ok()?),
            false => return None,
        };
        (h < 24 && m < 60).then_some(h * 60 + m)
    };
    let (from, to) = text.split_once('-')?;
    let (from, to) = (minute(from)?, minute(to)?);
    (from != to).then_some((from, to))
}

/// Whether `now` is within `notifications.quiet_hours` in this time zone.
pub fn is_quiet(value: &Value, zone: &str, now: time::OffsetDateTime) -> bool {
    let Some((from, to)) = value.as_str().and_then(hours) else {
        return false;
    };
    let local = jiff::Timestamp::from_second(now.unix_timestamp()).and_then(|t| t.in_tz(zone));
    let Ok(local) = local else { return false };
    let minute = i64::from(local.hour()) * 60 + i64::from(local.minute());
    match from < to {
        true => (from..to).contains(&minute),
        // Past midnight.
        false => minute >= from || minute < to,
    }
}

fn is_domain(s: &str) -> bool {
    let label = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    s == "localhost"
        || (s.len() <= 253
            && s.contains('.')
            && s.parse::<IpAddr>().is_err()
            && s.split('.').all(label))
}

fn is_origin(s: &str) -> bool {
    let Ok(url) = Url::parse(s) else { return false };
    let host = url.host_str().unwrap_or("");
    // Comparing with the serialised origin rules out paths, queries, and user names.
    url.origin().ascii_serialization() == s
        && is_domain(host)
        && (url.scheme() == "https" || (url.scheme() == "http" && host == "localhost"))
}

fn is_server(s: &str) -> bool {
    let Ok(url) = Url::parse(s) else { return false };
    s.len() <= 1000
        && matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn is_image(s: &str) -> bool {
    // Goes on a command line, so it must not look like an option.
    s.len() <= 300
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"./:_@-".contains(&b))
}

fn is_apple_id(s: &str) -> bool {
    s.len() == 10
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn is_bundle_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 155
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

fn is_apple_app_id(s: &str) -> bool {
    s.split_once('.')
        .is_some_and(|(team, bundle)| is_apple_id(team) && is_bundle_id(bundle))
}

fn is_host(s: &str) -> bool {
    let name = s.strip_prefix("*.").unwrap_or(s);
    name != "localhost" && is_domain(name)
}

impl Kind {
    pub fn schema(&self) -> Value {
        match self {
            Kind::Bool => json!({ "type": "boolean" }),
            Kind::Int { min, max } => json!({ "type": "integer", "minimum": min, "maximum": max }),
            Kind::Choice(options) => json!({ "type": "string", "enum": options }),
            Kind::IpAddress => json!({ "type": "string", "description": "IPv4 or IPv6 address" }),
            Kind::TimeZone
            | Kind::Hours
            | Kind::Image
            | Kind::Origin
            | Kind::Server
            | Kind::Domain
            | Kind::AppleId
            | Kind::Path
            | Kind::Voice
            | Kind::Style
            | Kind::BundleId => {
                json!({ "type": "string", "description": self.describe() })
            }
            Kind::AppleAppIds | Kind::Hosts => json!({
                "type": "array", "items": { "type": "string" }, "maxItems": 20,
                "description": self.describe()
            }),
        }
    }

    /// Returns what was expected if `value` is not acceptable.
    pub fn validate(&self, value: &Value) -> Result<(), String> {
        let ok = match self {
            Kind::Bool => value.is_boolean(),
            Kind::Int { min, max } => value.as_i64().is_some_and(|n| (*min..=*max).contains(&n)),
            Kind::Choice(options) => value.as_str().is_some_and(|s| options.contains(&s)),
            Kind::IpAddress => value.as_str().is_some_and(|s| s.parse::<IpAddr>().is_ok()),
            Kind::Origin => value.as_str().is_some_and(is_origin),
            Kind::Server => value.as_str().is_some_and(|s| s.is_empty() || is_server(s)),
            Kind::Domain => value.as_str().is_some_and(is_domain),
            Kind::Image => value
                .as_str()
                .is_some_and(|s| s == "built-in" || is_image(s)),
            Kind::Hours => value
                .as_str()
                .is_some_and(|s| s.is_empty() || hours(s).is_some()),
            Kind::TimeZone => value
                .as_str()
                .is_some_and(|s| s == "system" || jiff::tz::TimeZone::get(s).is_ok()),
            Kind::AppleId => value
                .as_str()
                .is_some_and(|s| s.is_empty() || is_apple_id(s)),
            Kind::BundleId => value
                .as_str()
                .is_some_and(|s| s.is_empty() || is_bundle_id(s)),
            Kind::Path => value.as_str().is_some_and(|s| {
                (s.starts_with('/') || s.starts_with("~/"))
                    && s.len() <= 1000
                    && !s.contains(['\0', '\n'])
            }),
            Kind::Voice => value
                .as_str()
                .is_some_and(|s| s.len() <= 200 && !s.chars().any(char::is_control)),
            Kind::Style => value
                .as_str()
                .is_some_and(|s| s.len() <= 1000 && !s.chars().any(char::is_control)),
            Kind::Hosts => value.as_array().is_some_and(|all| {
                all.len() <= 20 && all.iter().all(|h| h.as_str().is_some_and(is_host))
            }),
            Kind::AppleAppIds => value.as_array().is_some_and(|ids| {
                ids.len() <= 20
                    && ids
                        .iter()
                        .all(|id| id.as_str().is_some_and(is_apple_app_id))
            }),
        };
        if ok { Ok(()) } else { Err(self.describe()) }
    }

    /// What a value must be, in words.
    pub fn describe(&self) -> String {
        match self {
            Kind::Bool => "true or false".into(),
            Kind::Int { min, max } => format!("a whole number from {min} to {max}"),
            Kind::Choice(options) => format!("one of: {}", options.join(", ")),
            Kind::IpAddress => "an IP address".into(),
            Kind::Origin => {
                "an address like https://secret.example.com, or http://localhost with a port".into()
            }
            Kind::Server => {
                "an address like http://localhost:8888 or https://example.com/path, or empty".into()
            }
            Kind::Domain => "a domain like secret.example.com, or localhost".into(),
            Kind::Image => {
                "built-in, or a container image like docker.io/library/python:3.14".into()
            }
            Kind::Hours => "hours like 22:00-07:00, or empty for none".into(),
            Kind::TimeZone => {
                "a time zone like Europe/Berlin, or system for the server's own".into()
            }
            Kind::AppleId => "10 capital letters and digits, or empty".into(),
            Kind::BundleId => "a bundle ID like com.example.app, or empty".into(),
            Kind::Voice => "the name of a voice like alloy, or empty".into(),
            Kind::Style => "a description like Warm and lively, on one line, or empty".into(),
            Kind::Path => "a path like /etc/file or ~/file".into(),
            Kind::Hosts => "a list of up to 20 host names like example.com or *.example.com".into(),
            Kind::AppleAppIds => "a list of app IDs like ABCDE12345.com.example.app".into(),
        }
    }
}

pub struct SettingDef {
    pub key: &'static str,
    pub summary: &'static str,
    pub kind: Kind,
    pub default: fn() -> Value,
    /// Where the setting may be stored. System scope always needs an admin.
    pub scopes: &'static [Scope],
    /// The new value is only used after the server restarts.
    pub needs_restart: bool,
    /// Affects security or public exposure, so the user must confirm a change.
    pub needs_confirmation: bool,
}

/// Keys that server code reads by name.
pub mod keys {
    pub const BIND_ADDRESS: &str = "server.bind_address";
    pub const PORT: &str = "server.port";
    pub const TIME_ZONE: &str = "general.time_zone";
    pub const LOG_LEVEL: &str = "logging.level";
    pub const PAGE_SIZE: &str = "api.default_page_size";
    pub const MODEL_IDLE_TIMEOUT: &str = "models.idle_timeout_seconds";
    pub const QUEUE_METRIC: &str = "queue.metric";
    pub const QUEUE_SMOOTHING: &str = "queue.smoothing_seconds";
    pub const QUEUE_WARM_UP: &str = "queue.warm_up_seconds";
    pub const QUEUE_AUTOMATIC_DELAY: &str = "queue.automatic_delay_seconds";
    pub const CACHED_CHATS: &str = "chat.cached_chats";
    pub const DEFAULT_CONTEXT: &str = "chat.default_context_length";
    pub const SUMMARISE_AT: &str = "chat.summarise_at_percent";
    pub const AUTOMATIC_TITLES: &str = "chat.automatic_titles";
    pub const MAX_TOOL_ROUNDS: &str = "chat.max_tool_rounds";
    pub const MAX_AUTOMATIC_TURNS: &str = "chat.max_automatic_turns";
    pub const USE_SANDBOX: &str = "execution.use_sandbox";
    pub const TIME_LIMIT: &str = "execution.time_limit_seconds";
    pub const BACKGROUND_LIMIT: &str = "execution.background_limit_minutes";
    pub const MAX_OUTPUT: &str = "execution.max_output_mb";
    pub const KEEP_COMMANDS: &str = "execution.keep_days";
    pub const MAX_FILE: &str = "files.max_file_mb";
    pub const STORAGE_LIMIT: &str = "files.user_limit_mb";
    pub const HEALTH_SECONDS: &str = "services.health_seconds";
    pub const CLAUDE_HOSTS: &str = "claude_code.hosts";
    pub const TUNNEL_CONFIG: &str = "tunnel.config";
    pub const TUNNEL_AGENT: &str = "tunnel.launch_agent";
    pub const TUNNEL_PATIENCE: &str = "tunnel.wait_seconds";
    pub const TUNNEL_PORT: &str = "tunnel.metrics_port";
    pub const SHARING: &str = "sharing.enabled";
    pub const FIRST_PORT: &str = "services.first_port";
    pub const WEBHOOK_BODY: &str = "webhooks.max_body_kb";
    pub const WEBHOOK_RATE: &str = "webhooks.per_minute";
    pub const EMAIL_LIMIT: &str = "email.user_limit_mb";
    pub const SEARXNG: &str = "web.searxng_url";
    pub const LISTED_TOOLS: &str = "mcp.max_listed_tools";
    pub const SANDBOX_IMAGE: &str = "sandbox.image";
    pub const SANDBOX_INTERNET: &str = "sandbox.internet";
    pub const SANDBOX_MEMORY: &str = "sandbox.memory_mb";
    pub const SANDBOX_CPUS: &str = "sandbox.cpus";
    pub const SANDBOX_PROCESSES: &str = "sandbox.processes";
    pub const SANDBOX_DISK: &str = "sandbox.disk_gb";
    pub const SANDBOX_IDLE: &str = "sandbox.idle_minutes";
    pub const CORE_LIMIT: &str = "memory.core_token_limit";
    pub const AUTOMATIC_RECALL: &str = "memory.automatic_recall";
    pub const RECALL_LIMIT: &str = "memory.recall_token_limit";
    pub const MIN_SIMILARITY: &str = "memory.min_similarity_percent";
    pub const RECALL_CHATS: &str = "memory.recall_past_chats";
    pub const NOTIFY_RESPONSE: &str = "notifications.response_finished";
    pub const NOTIFY_WAITING: &str = "notifications.waiting";
    pub const NOTIFY_JOB: &str = "notifications.job_finished";
    pub const NOTIFY_SCHEDULE: &str = "notifications.schedule_finished";
    pub const NOTIFY_WEBHOOK: &str = "notifications.webhook_finished";
    pub const NOTIFY_SIGN_UP: &str = "notifications.sign_up";
    pub const NOTIFY_BACKUP: &str = "notifications.backup_failed";
    pub const BACKUP_FOLDER: &str = "backup.folder";
    pub const BACKUP_HOURS: &str = "backup.every_hours";
    pub const BACKUP_KEEP: &str = "backup.keep";
    pub const NOTIFY_ASSISTANT: &str = "notifications.assistant";
    pub const NOTIFY_CONTENT: &str = "notifications.show_content";
    pub const QUIET_HOURS: &str = "notifications.quiet_hours";
    pub const APNS_KEY_ID: &str = "apns.key_id";
    pub const APNS_TEAM_ID: &str = "apns.team_id";
    pub const APNS_TOPIC: &str = "apns.topic";
    pub const VOICE_SPEAKER: &str = "voice.speaker";
    pub const VOICE_STYLE: &str = "voice.style";
    pub const VOICE_SPEED: &str = "voice.speed_percent";
    pub const REQUESTS_PER_MINUTE: &str = "api.requests_per_minute";
    pub const CLIENT_IP_HEADER: &str = "server.client_ip_header";
    pub const PUBLIC_URL: &str = "auth.public_url";
    pub const PASSKEY_DOMAIN: &str = "auth.passkey_domain";
    pub const APPLE_APP_IDS: &str = "auth.apple_app_ids";
    pub const ALLOW_SIGN_UPS: &str = "auth.allow_sign_ups";
    pub const MAX_PENDING_SIGN_UPS: &str = "auth.max_pending_sign_ups";
    pub const SESSION_IDLE_DAYS: &str = "auth.session_idle_days";
    pub const ATTEMPTS_PER_MINUTE: &str = "auth.attempts_per_minute";
}

/// A system setting that applies at once.
const fn system(
    key: &'static str,
    summary: &'static str,
    kind: Kind,
    default: fn() -> Value,
) -> SettingDef {
    SettingDef {
        key,
        summary,
        kind,
        default,
        scopes: &[Scope::System],
        needs_restart: false,
        needs_confirmation: false,
    }
}

/// A system setting that affects who can get in.
const fn security(
    key: &'static str,
    summary: &'static str,
    kind: Kind,
    default: fn() -> Value,
) -> SettingDef {
    SettingDef {
        needs_confirmation: true,
        ..system(key, summary, kind, default)
    }
}

const PROFILE_AND_ABOVE: &[Scope] = &[Scope::System, Scope::User, Scope::Profile];
const ALL_SCOPES: &[Scope] = &[Scope::System, Scope::User, Scope::Profile, Scope::Chat];

fn builtin() -> Vec<SettingDef> {
    vec![
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::TIME_ZONE,
                "The time zone for dates and for new schedules.",
                Kind::TimeZone,
                || json!("system"),
            )
        },
        security(
            keys::PUBLIC_URL,
            "The address people use to reach Secret. Sign-in only works from here and from linked apps.",
            Kind::Origin,
            || json!("http://localhost:8420"),
        ),
        security(
            keys::PASSKEY_DOMAIN,
            "The domain passkeys belong to: the host in auth.public_url or a parent of it. Changing it stops every existing passkey from working.",
            Kind::Domain,
            || json!("localhost"),
        ),
        security(
            keys::APPLE_APP_IDS,
            "Apple apps that may use this server's passkeys, as team ID, dot, bundle ID.",
            Kind::AppleAppIds,
            || json!([]),
        ),
        security(
            keys::ALLOW_SIGN_UPS,
            "Whether new people can sign up. They still need an admin's approval.",
            Kind::Bool,
            || json!(true),
        ),
        security(
            keys::MAX_PENDING_SIGN_UPS,
            "Sign-ups that can wait for approval before new ones are refused.",
            Kind::Int {
                min: 0,
                max: 10_000,
            },
            || json!(20),
        ),
        security(
            keys::SESSION_IDLE_DAYS,
            "Days without use after which a session ends.",
            Kind::Int { min: 1, max: 365 },
            || json!(30),
        ),
        security(
            keys::ATTEMPTS_PER_MINUTE,
            "Sign-up, sign-in, and recovery requests allowed per minute from one address.",
            Kind::Int {
                min: 1,
                max: 10_000,
            },
            || json!(20),
        ),
        security(
            keys::CLIENT_IP_HEADER,
            "Header that holds the visitor's address when a proxy on this machine forwards requests. Choose cf-connecting-ip for Cloudflare Tunnel. Only trusted from this machine.",
            Kind::Choice(&["none", "cf-connecting-ip", "x-real-ip"]),
            || json!("none"),
        ),
        system(
            keys::MODEL_IDLE_TIMEOUT,
            "Seconds to wait for a model server that sends nothing. Large prompts can take minutes before the first word.",
            Kind::Int { min: 5, max: 3600 },
            || json!(300),
        ),
        system(
            keys::QUEUE_METRIC,
            "What counts as this machine's load when deciding whether another local chat can start.",
            Kind::Choice(&["highest", "gpu", "memory", "cpu"]),
            || json!("highest"),
        ),
        system(
            keys::QUEUE_SMOOTHING,
            "Seconds over which load is averaged, so a brief spike or dip does not decide.",
            Kind::Int { min: 1, max: 120 },
            || json!(5),
        ),
        system(
            keys::QUEUE_WARM_UP,
            "Seconds after a local chat starts before its load can be judged. No other local chat starts meanwhile.",
            Kind::Int { min: 0, max: 600 },
            || json!(10),
        ),
        system(
            keys::QUEUE_AUTOMATIC_DELAY,
            "How many seconds later scheduled and triggered chats count as having arrived, so people go first.",
            Kind::Int {
                min: 0,
                max: 86_400,
            },
            || json!(600),
        ),
        system(
            keys::CACHED_CHATS,
            "How many recently used chats are kept in memory.",
            Kind::Int {
                min: 0,
                max: 10_000,
            },
            || json!(50),
        ),
        system(
            keys::DEFAULT_CONTEXT,
            "Context length, in tokens, assumed for models that do not report one.",
            Kind::Int {
                min: 512,
                max: 10_000_000,
            },
            || json!(32_768),
        ),
        SettingDef {
            scopes: ALL_SCOPES,
            ..system(
                keys::SUMMARISE_AT,
                "How full the model's context may get, in percent, before older messages are summarised for it.",
                Kind::Int { min: 20, max: 95 },
                || json!(75),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::AUTOMATIC_TITLES,
                "Whether the utility model writes titles for new chats. Without one, the first words are used.",
                Kind::Bool,
                || json!(true),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::MAX_TOOL_ROUNDS,
                "How many times in a row the assistant may use tools before it must answer.",
                Kind::Int { min: 0, max: 200 },
                || json!(20),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::MAX_AUTOMATIC_TURNS,
                "How many times in a row a chat may continue on its own, such as when a background command ends, before a person must say something.",
                Kind::Int { min: 0, max: 1000 },
                || json!(10),
            )
        },
        SettingDef {
            scopes: ALL_SCOPES,
            ..security(
                keys::USE_SANDBOX,
                "Run code in the sandbox even for people who may run it directly on this machine.",
                Kind::Bool,
                || json!(false),
            )
        },
        system(
            keys::TIME_LIMIT,
            "How long a command may run while the chat waits for it, in seconds, unless the assistant asks for more, up to an hour.",
            Kind::Int { min: 1, max: 3600 },
            || json!(120),
        ),
        system(
            keys::BACKGROUND_LIMIT,
            "How long a background command may run, in minutes.",
            Kind::Int {
                min: 1,
                max: 43_200,
            },
            || json!(1440),
        ),
        system(
            keys::MAX_OUTPUT,
            "The most output saved for one command, in megabytes. The rest is dropped.",
            Kind::Int {
                min: 1,
                max: 10_000,
            },
            || json!(20),
        ),
        system(
            keys::KEEP_COMMANDS,
            "How many days finished commands and their output are kept.",
            Kind::Int { min: 1, max: 3650 },
            || json!(30),
        ),
        system(
            keys::MAX_FILE,
            "The largest file that can be stored, in megabytes.",
            Kind::Int {
                min: 1,
                max: 10_000,
            },
            || json!(100),
        ),
        security(
            keys::CLAUDE_HOSTS,
            "Hosts that commands of Claude Code can reach when the assistant hands work to it.",
            Kind::Hosts,
            || {
                json!([
                    "crates.io",
                    "index.crates.io",
                    "static.crates.io",
                    "registry.npmjs.org",
                    "pypi.org",
                    "files.pythonhosted.org",
                    "proxy.golang.org",
                    "sum.golang.org"
                ])
            },
        ),
        security(
            keys::TUNNEL_CONFIG,
            "The configuration file of this machine's Cloudflare Tunnel.",
            Kind::Path,
            || json!("~/.cloudflared/config.yml"),
        ),
        security(
            keys::TUNNEL_AGENT,
            "The label of the launch agent that runs the tunnel, which is restarted after a change.",
            Kind::BundleId,
            || json!("com.cloudflare.cloudflared"),
        ),
        system(
            keys::TUNNEL_PATIENCE,
            "How long the tunnel may take to come up after a change, before the change is undone.",
            Kind::Int { min: 5, max: 300 },
            || json!(30),
        ),
        system(
            keys::TUNNEL_PORT,
            "The port on 127.0.0.1 where cloudflared says whether the tunnel is up.",
            Kind::Int {
                min: 1,
                max: 65_535,
            },
            || json!(20_241),
        ),
        security(
            keys::SHARING,
            "Whether users can make links that show files and chats to everyone who has them. If off, existing links do not work either.",
            Kind::Bool,
            || json!(true),
        ),
        system(
            keys::HEALTH_SECONDS,
            "How often services are asked whether they still work, in seconds.",
            Kind::Int { min: 1, max: 3600 },
            || json!(30),
        ),
        system(
            keys::FIRST_PORT,
            "Services that need a port get one of the 1000 from here on.",
            Kind::Int {
                min: 1024,
                max: 64_000,
            },
            || json!(18_000),
        ),
        system(
            keys::WEBHOOK_BODY,
            "The largest webhook delivery accepted, in kilobytes.",
            Kind::Int {
                min: 1,
                max: 25_600,
            },
            || json!(1024),
        ),
        system(
            keys::WEBHOOK_RATE,
            "How many deliveries each webhook accepts in a minute.",
            Kind::Int { min: 1, max: 6000 },
            || json!(60),
        ),
        system(
            keys::EMAIL_LIMIT,
            "How much mail each user can keep, in megabytes. Once full, new mail is refused, not lost silently.",
            Kind::Int {
                min: 1,
                max: 1_000_000,
            },
            || json!(1000),
        ),
        system(
            keys::LISTED_TOOLS,
            "With more tools of MCP servers than this, a chat gets a tool to search them instead, as every listed tool takes up context.",
            Kind::Int { min: 0, max: 500 },
            || json!(30),
        ),
        system(
            keys::STORAGE_LIMIT,
            "How much each user's files may take up, with all their versions, in megabytes.",
            Kind::Int {
                min: 1,
                max: 10_000_000,
            },
            || json!(5000),
        ),
        security(
            keys::SANDBOX_IMAGE,
            "The Linux system that sandboxes run. The built-in one has Python, Node, and the browser. Another one needs Python 3.9 or later, and there is no browser with it. After changing it, run `secret sandbox setup`.",
            Kind::Image,
            || json!("built-in"),
        ),
        security(
            keys::SANDBOX_INTERNET,
            "Whether sandboxed code can reach the public internet. It can never reach this machine or its network.",
            Kind::Bool,
            || json!(true),
        ),
        system(
            keys::SANDBOX_MEMORY,
            "Memory for each user's sandbox, in megabytes. Applies when it next starts.",
            Kind::Int {
                min: 256,
                max: 65_536,
            },
            || json!(2048),
        ),
        system(
            keys::SANDBOX_CPUS,
            "Processor cores for each user's sandbox. Applies when it next starts.",
            Kind::Int { min: 1, max: 64 },
            || json!(2),
        ),
        system(
            keys::SANDBOX_PROCESSES,
            "The most processes and threads in each user's sandbox. Applies when it next starts.",
            Kind::Int {
                min: 32,
                max: 10_000,
            },
            || json!(1024),
        ),
        system(
            keys::SANDBOX_DISK,
            "Disk space for each user's sandbox, in gigabytes. Applies to new sandboxes and after erasing one.",
            Kind::Int { min: 1, max: 1000 },
            || json!(10),
        ),
        system(
            keys::SANDBOX_IDLE,
            "Stop a sandbox after this many minutes without anything running. Its files stay.",
            Kind::Int {
                min: 1,
                max: 10_080,
            },
            || json!(10),
        ),
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::CORE_LIMIT,
                "Most tokens that core memory (SOUL.md and rules) may take, for each profile and for global memory. It is part of every prompt.",
                Kind::Int {
                    min: 100,
                    max: 50_000,
                },
                || json!(1500),
            )
        },
        SettingDef {
            scopes: ALL_SCOPES,
            ..system(
                keys::AUTOMATIC_RECALL,
                "Whether related memories are looked up for every message. If not, the assistant can still search when it wants to.",
                Kind::Bool,
                || json!(true),
            )
        },
        SettingDef {
            scopes: ALL_SCOPES,
            ..system(
                keys::RECALL_LIMIT,
                "Most tokens of memories added to a message automatically.",
                Kind::Int {
                    min: 100,
                    max: 50_000,
                },
                || json!(1200),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::MIN_SIMILARITY,
                "How close in meaning, in percent, a memory must be to be found by meaning. The right value depends on the embedding model.",
                Kind::Int { min: 0, max: 100 },
                || json!(35),
            )
        },
        SettingDef {
            scopes: ALL_SCOPES,
            ..system(
                keys::RECALL_CHATS,
                "Whether past chats are searched along with memories and documents.",
                Kind::Bool,
                || json!(true),
            )
        },
        SettingDef {
            scopes: &[Scope::System, Scope::User],
            ..system(
                keys::VOICE_SPEAKER,
                "Which voice of the speech model reads answers aloud. Empty leaves it to the server, but some, such as OpenAI's, insist on one.",
                Kind::Voice,
                || json!(""),
            )
        },
        SettingDef {
            scopes: &[Scope::System, Scope::User],
            ..system(
                keys::VOICE_STYLE,
                "How answers are read aloud, in words, such as: Warm and lively, like chatting with a friend. Only some speech models follow it, such as Qwen3-TTS CustomVoice 1.7B. Others, such as Kokoro, ignore it.",
                Kind::Style,
                || json!(""),
            )
        },
        SettingDef {
            scopes: &[Scope::System, Scope::User],
            ..system(
                keys::VOICE_SPEED,
                "How fast answers are read aloud, in percent of the voice's own pace.",
                Kind::Int { min: 25, max: 400 },
                || json!(100),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::NOTIFY_RESPONSE,
                "Tell me when an answer to my message is finished.",
                Kind::Bool,
                || json!(true),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::NOTIFY_WAITING,
                "Tell me when a chat waits for my approval or answer.",
                Kind::Bool,
                || json!(true),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::NOTIFY_JOB,
                "Tell me when a background job has ended.",
                Kind::Bool,
                || json!(true),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::NOTIFY_SCHEDULE,
                "Tell me when a scheduled chat has finished.",
                Kind::Bool,
                || json!(true),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::NOTIFY_WEBHOOK,
                "Tell me when a chat that a webhook started has finished.",
                Kind::Bool,
                || json!(true),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::NOTIFY_SIGN_UP,
                "Tell me when someone signs up and waits to be let in. Only for admins.",
                Kind::Bool,
                || json!(true),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::NOTIFY_BACKUP,
                "Tell me when a backup could not be made. Only for admins.",
                Kind::Bool,
                || json!(true),
            )
        },
        security(
            keys::BACKUP_FOLDER,
            "Where backups go, best on another drive. The folder that it is in must be there. Unless you choose one, they go next to Secret's other data.",
            Kind::Path,
            || json!("~/Library/Application Support/Secret/backups"),
        ),
        system(
            keys::BACKUP_HOURS,
            "How many hours after the last backup the next one is made. 0 for never. Needs `secret backup setup` first.",
            Kind::Int { min: 0, max: 720 },
            || json!(24),
        ),
        system(
            keys::BACKUP_KEEP,
            "How many backups are kept. Older ones are deleted when a new one is made on schedule.",
            Kind::Int { min: 1, max: 1000 },
            || json!(14),
        ),
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::NOTIFY_ASSISTANT,
                "Let the assistant send me notifications.",
                Kind::Bool,
                || json!(true),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::NOTIFY_CONTENT,
                "Show titles and messages in notifications. Otherwise they only say what happened, and Apple learns nothing else.",
                Kind::Bool,
                || json!(false),
            )
        },
        SettingDef {
            scopes: PROFILE_AND_ABOVE,
            ..system(
                keys::QUIET_HOURS,
                "When notifications arrive without sound and without lighting up the screen, in your time zone.",
                Kind::Hours,
                || json!(""),
            )
        },
        system(
            keys::APNS_KEY_ID,
            "Key ID of the Apple push notification key.",
            Kind::AppleId,
            || json!(""),
        ),
        system(
            keys::APNS_TEAM_ID,
            "Apple team that owns the push notification key.",
            Kind::AppleId,
            || json!(""),
        ),
        system(
            keys::APNS_TOPIC,
            "Bundle ID of the app that receives push notifications.",
            Kind::BundleId,
            || json!(""),
        ),
        system(
            keys::REQUESTS_PER_MINUTE,
            "Requests allowed per minute from one address.",
            Kind::Int {
                min: 10,
                max: 1_000_000,
            },
            || json!(600),
        ),
        security(
            keys::SEARXNG,
            "A SearXNG server to search the web with. It gets everyone's searches, and may be on this machine or its network. Its settings.yml must list json under search.formats. If empty, DuckDuckGo is used, which often refuses.",
            Kind::Server,
            || json!(""),
        ),
        SettingDef {
            key: keys::PAGE_SIZE,
            summary: "Items returned by list endpoints when the request gives no limit.",
            kind: Kind::Int { min: 1, max: 200 },
            default: || json!(50),
            scopes: &[Scope::System, Scope::User],
            needs_restart: false,
            needs_confirmation: false,
        },
        SettingDef {
            key: keys::LOG_LEVEL,
            summary: "How much detail the server logs.",
            kind: Kind::Choice(&["error", "warn", "info", "debug", "trace"]),
            default: || json!("info"),
            scopes: &[Scope::System],
            needs_restart: false,
            needs_confirmation: false,
        },
        SettingDef {
            key: keys::BIND_ADDRESS,
            summary: "Network address the server listens on. Anything other than a loopback address exposes Secret to the network.",
            kind: Kind::IpAddress,
            default: || json!("127.0.0.1"),
            scopes: &[Scope::System],
            needs_restart: true,
            needs_confirmation: true,
        },
        SettingDef {
            key: keys::PORT,
            summary: "Port the server listens on.",
            kind: Kind::Int { min: 1, max: 65535 },
            default: || json!(8420),
            scopes: &[Scope::System],
            needs_restart: true,
            needs_confirmation: false,
        },
    ]
}

/// A function-calling definition for a model.
#[derive(Debug, Clone, Serialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

pub struct Registry {
    defs: Vec<SettingDef>,
}

impl Registry {
    pub fn builtin() -> Self {
        Registry::new(builtin())
    }

    /// Panics on a broken definition, since that is a programming error.
    pub fn new(mut defs: Vec<SettingDef>) -> Self {
        defs.sort_by_key(|d| d.key);
        for def in &defs {
            assert!(
                !def.key.is_empty()
                    && def.key.bytes().all(|b| b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || b"._".contains(&b)),
                "bad setting key {:?}",
                def.key
            );
            assert!(!def.scopes.is_empty(), "{} has no scopes", def.key);
            if let Err(expected) = def.kind.validate(&(def.default)()) {
                panic!("default for {} is not {expected}", def.key);
            }
        }
        assert!(
            defs.windows(2).all(|w| w[0].key != w[1].key),
            "duplicate setting key"
        );
        Registry { defs }
    }

    pub fn iter(&self) -> impl Iterator<Item = &SettingDef> {
        self.defs.iter()
    }

    pub fn get(&self, key: &str) -> Option<&SettingDef> {
        self.defs.iter().find(|d| d.key == key)
    }

    /// Three tools per setting: read, change, and reset.
    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        self.defs
            .iter()
            .flat_map(|def| {
                let name = def.key.replace('.', "_");
                let scope = json!({ "type": "string", "enum": def.scopes });
                let mut value = def.kind.schema();
                value["default"] = (def.default)();
                let object = |properties: Value, required: Value| {
                    json!({
                        "type": "object",
                        "properties": properties,
                        "required": required,
                        "additionalProperties": false,
                    })
                };
                [
                    ToolDefinition {
                        name: format!("get_setting_{name}"),
                        description: format!("Read {}. {}", def.key, def.summary),
                        parameters: object(json!({}), json!([])),
                    },
                    ToolDefinition {
                        name: format!("set_setting_{name}"),
                        description: format!("Change {}. {}", def.key, def.summary),
                        parameters: object(
                            json!({ "value": value, "scope": scope.clone() }),
                            json!(["value", "scope"]),
                        ),
                    },
                    ToolDefinition {
                        name: format!("reset_setting_{name}"),
                        description: format!(
                            "Remove the stored value of {} so a less specific one applies.",
                            def.key
                        ),
                        parameters: object(json!({ "scope": scope }), json!(["scope"])),
                    },
                ]
            })
            .collect()
    }

    /// The contents of `docs/settings.md`.
    pub fn to_markdown(&self) -> String {
        let mut out = String::from(
            "# Settings\n\nGenerated by `secret settings-docs`. Do not edit by hand.\n\n\
             The most specific stored value wins: chat, then profile, then user, then system, then the default.\n",
        );
        for def in &self.defs {
            let scopes: Vec<_> = def.scopes.iter().map(|s| s.as_str()).collect();
            out += &format!(
                "\n## `{}`\n\n{}\n\n- Endpoint: `/v1/settings/{}`\n- Value: {}\n- Default: `{}`\n- Scopes: {}\n- Needs restart: {}\n- Needs confirmation: {}\n",
                def.key,
                def.summary,
                def.key,
                def.kind.describe(),
                (def.default)(),
                scopes.join(", "),
                if def.needs_restart { "yes" } else { "no" },
                if def.needs_confirmation { "yes" } else { "no" },
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_reject_wrong_values() {
        let int = Kind::Int { min: 1, max: 5 };
        assert!(int.validate(&json!(5)).is_ok());
        for bad in [json!(0), json!(6), json!(2.5), json!("2"), json!(null)] {
            assert!(int.validate(&bad).is_err(), "{bad}");
        }
        assert!(Kind::Choice(&["a"]).validate(&json!("b")).is_err());
        assert!(Kind::Bool.validate(&json!("true")).is_err());
        assert!(Kind::IpAddress.validate(&json!("::1")).is_ok());
        assert!(Kind::IpAddress.validate(&json!("localhost")).is_err());
    }

    #[test]
    fn paths_and_hosts_are_checked() {
        assert!(Kind::Path.validate(&json!("~/a b")).is_ok());
        assert!(Kind::Path.validate(&json!("a/b")).is_err());
        assert!(Kind::Style.validate(&json!("Warm, \"lively\"")).is_ok());
        assert!(Kind::Style.validate(&json!("a\nb")).is_err());
        assert!(
            Kind::Hosts
                .validate(&json!(["*.example.com", "a.org"]))
                .is_ok()
        );
        for bad in [
            json!(["*"]),
            json!(["localhost"]),
            json!(["127.0.0.1"]),
            json!("a.org"),
        ] {
            assert!(Kind::Hosts.validate(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn quiet_hours_go_past_midnight_and_follow_the_time_zone() {
        for bad in ["22-7", "22:00", "24:00-07:00", "07:00-07:00", "7:00-08:00"] {
            assert!(Kind::Hours.validate(&json!(bad)).is_err(), "{bad}");
        }
        let at = |hour: i64| time::OffsetDateTime::from_unix_timestamp(hour * 3600).unwrap();
        let quiet = |hours: &str, zone: &str, hour: i64| is_quiet(&json!(hours), zone, at(hour));
        assert!(quiet("22:00-07:00", "UTC", 23) && quiet("22:00-07:00", "UTC", 6));
        assert!(!quiet("22:00-07:00", "UTC", 7) && !quiet("22:00-07:00", "UTC", 12));
        assert!(quiet("22:00-07:00", "Asia/Singapore", 15));
        assert!(quiet("12:00-13:00", "UTC", 12) && !quiet("", "UTC", 12));
    }

    #[test]
    fn addresses_and_app_ids_are_checked() {
        let check = |kind: Kind, good: &[&str], bad: &[&str]| {
            for s in good {
                assert!(kind.validate(&json!(s)).is_ok(), "{s}");
            }
            for s in bad {
                assert!(kind.validate(&json!(s)).is_err(), "{s}");
            }
        };
        check(
            Kind::Origin,
            &[
                "https://a.example.com",
                "https://a.example.com:8443",
                "http://localhost:8420",
            ],
            &[
                "http://a.example.com",
                "https://a.example.com/",
                "https://a.example.com/x",
                "https://u@a.example.com",
                "https://1.2.3.4",
                "ftp://localhost",
                "a.example.com",
                "",
            ],
        );
        check(
            Kind::Domain,
            &["localhost", "secret.example.com"],
            &[
                "example",
                "Example.com",
                "https://example.com",
                "a..com",
                "-a.com",
                "1.2.3.4",
                "",
            ],
        );
        check(
            Kind::Server,
            &[
                "",
                "http://localhost:8888",
                "http://192.168.1.5:8888/",
                "https://example.com/searxng",
            ],
            &[
                "localhost:8888",
                "ftp://example.com",
                "file:///etc/passwd",
                "https://u:p@example.com",
                "https://example.com/?q=x",
                "https://example.com/#x",
            ],
        );
        check(
            Kind::AppleId,
            &["", "ABCDE12345"],
            &["ABCDE1234", "abcde12345", "ABCDE-2345"],
        );
        check(
            Kind::BundleId,
            &["", "com.example.app"],
            &["com.example app", "com/example"],
        );
        let ids = |s: &str| Kind::AppleAppIds.validate(&json!([s])).is_ok();
        assert!(ids("ABCDE12345.com.example.app"));
        for bad in [
            "com.example.app",
            "ABCDE12345",
            "ABCDE12345.",
            "ABCDE12345.a b",
            "abcde12345.a",
        ] {
            assert!(!ids(bad), "{bad}");
        }
    }

    #[test]
    fn every_setting_has_uniquely_named_tools() {
        let registry = Registry::builtin();
        let tools = registry.tool_definitions();
        let names: std::collections::HashSet<_> = tools.iter().map(|t| &t.name).collect();
        assert_eq!(names.len(), registry.iter().count() * 3);
        // The limit most function-calling servers apply.
        assert!(names.iter().all(|n| n.len() <= 64));
    }

    #[test]
    fn docs_are_current() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/settings.md");
        let on_disk = std::fs::read_to_string(path).unwrap_or_default();
        assert!(
            on_disk == Registry::builtin().to_markdown(),
            "docs/settings.md is out of date; run: cargo run -p secret-cli -- settings-docs > docs/settings.md"
        );
    }
}
