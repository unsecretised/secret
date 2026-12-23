//! `secret onboard`: a guided setup in the terminal.
//!
//! Every screen shows what is already in place, so setup can be stopped at any
//! point and run again. Nothing about progress is stored.

use std::io::IsTerminal;
use std::sync::Arc;

use anyhow::{Context as _, bail};
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Position};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use secret_auth::{AuthService, SetupCode};
use secret_db::PgPool;
use secret_db::models::Endpoint;
use secret_db::settings::Target;
use secret_exec::Sandboxes;
use secret_models::{EndpointChanges, ModelService, NewEndpoint, Role};
use secret_settings::{Registry, SettingsService, keys};
use secret_types::Actor;
use serde_json::{Value, json};
use url::Url;

use crate::database::{DEFAULT_ADMIN_URL, Database};
use crate::doctor;
use crate::push;
use crate::service::{self, ServiceManager};

const STEPS: [&str; 7] = [
    "Database",
    "Address",
    "Models",
    "Code",
    "Extras",
    "Service",
    "Admin account",
];
const DATABASE: usize = 0;
const ADDRESS: usize = 1;
const MODELS: usize = 2;
const CODE: usize = 3;
const EXTRAS: usize = 4;
const SERVICE: usize = 5;
const ACCOUNT: usize = 6;

struct Field {
    label: &'static str,
    help: &'static str,
    value: String,
    /// If not empty, the space bar goes through these instead of typing.
    choices: Vec<String>,
    /// Shown as dots.
    hidden: bool,
}

impl Field {
    fn text(label: &'static str, help: &'static str, value: impl Into<String>) -> Field {
        Field {
            label,
            help,
            value: value.into(),
            choices: Vec::new(),
            hidden: false,
        }
    }

    fn choice(
        label: &'static str,
        help: &'static str,
        value: impl Into<String>,
        choices: impl IntoIterator<Item = impl Into<String>>,
    ) -> Field {
        Field {
            choices: choices.into_iter().map(Into::into).collect(),
            ..Field::text(label, help, value)
        }
    }

    fn yes_no(label: &'static str, help: &'static str, value: bool) -> Field {
        Field::choice(label, help, if value { "yes" } else { "no" }, ["yes", "no"])
    }

    /// Moves to the next choice that starts with `letter`, or just the next.
    fn next_choice(&mut self, letter: Option<char>) {
        let count = self.choices.len();
        let now = self.choices.iter().position(|c| *c == self.value);
        let from = now.map_or(0, |i| i + 1);
        let next = (from..from + count).map(|i| &self.choices[i % count]);
        let fits = |choice: &&String| {
            letter.is_none_or(|l| choice.to_lowercase().starts_with(l.to_ascii_lowercase()))
        };
        if let Some(choice) = next.into_iter().find(fits) {
            self.value = choice.clone();
        }
    }

    fn shown(&self) -> String {
        if self.hidden {
            "•".repeat(self.value.chars().count())
        } else {
            self.value.clone()
        }
    }
}

const URL: usize = 0;
const DOMAIN: usize = 1;
const APPS: usize = 2;
const TUNNEL: usize = 3;

/// Fields of the code step.
const SANDBOX: usize = 0;
const INTERNET: usize = 1;
const ALWAYS_SANDBOX: usize = 2;
const MAC_ACCESS: usize = 3;

/// Fields of the extras step.
const KEY_FILE: usize = 0;
const KEY_ID: usize = 1;
const TEAM_ID: usize = 2;
const TOPIC: usize = 3;

/// Fields of the first half of the models step.
const NAME: usize = 0;
const BASE_URL: usize = 1;
const API_KEY: usize = 2;
const IS_LOCAL: usize = 3;
/// Fields of the second half.
const CHAT: usize = 0;
const UTILITY: usize = 1;
const EMBEDDINGS: usize = 2;
const RERANKING: usize = 3;
const METRIC: usize = 4;
const NONE: &str = "none";

struct Services {
    pool: PgPool,
    auth: AuthService,
    settings: SettingsService,
}

enum Notice {
    Info(String),
    Warning(String),
    Error(String),
}

#[derive(PartialEq)]
pub enum Flow {
    Continue,
    Finished,
}

pub struct Onboarding {
    db: Database,
    manager: Box<dyn ServiceManager>,
    services: Option<Services>,
    step: usize,
    lines: Vec<String>,
    fields: Vec<Field>,
    focus: usize,
    notice: Option<Notice>,
    /// The user has seen the warning about passkeys and pressed Enter again.
    accepted_domain: Option<String>,
    /// In the models step: the endpoint works, and models are being assigned.
    assigning: bool,
    /// Shown again after the full-screen view closes.
    pub farewell: Vec<String>,
}

pub async fn run(db: Database) -> anyhow::Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!(
            "onboarding needs a terminal; use `secret init-db` and `secret setup-code` in scripts"
        );
    }
    let mut app = Onboarding::new(db, service::manager()?);
    let mut terminal = ratatui::init();
    let result = async {
        terminal.draw(|frame| app.draw(frame, true))?;
        app.enter(0).await;
        loop {
            terminal.draw(|frame| app.draw(frame, false))?;
            let key = match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => key,
                _ => continue,
            };
            if key.code == KeyCode::Enter {
                terminal.draw(|frame| app.draw(frame, true))?;
            }
            if app.handle(key).await == Flow::Finished {
                return anyhow::Ok(());
            }
        }
    }
    .await;
    ratatui::restore();
    for line in &app.farewell {
        println!("{line}");
    }
    result
}

impl Onboarding {
    pub fn new(db: Database, manager: Box<dyn ServiceManager>) -> Self {
        Onboarding {
            db,
            manager,
            services: None,
            step: 0,
            lines: Vec::new(),
            fields: Vec::new(),
            focus: 0,
            notice: None,
            accepted_domain: None,
            assigning: false,
            farewell: Vec::new(),
        }
    }

    fn services(&self) -> &Services {
        self.services
            .as_ref()
            .expect("set before leaving the first step")
    }

    /// Shows a step, starting from the current state of the system.
    pub async fn enter(&mut self, step: usize) {
        self.step = step;
        self.lines.clear();
        self.fields.clear();
        self.focus = 0;
        self.notice = None;
        self.assigning = false;
        let result = match step {
            DATABASE => self.enter_database().await,
            ADDRESS => self.enter_address().await,
            MODELS => self.enter_endpoint().await,
            CODE => self.enter_code().await,
            EXTRAS => self.enter_extras().await,
            SERVICE => {
                self.enter_service();
                Ok(())
            }
            _ => self.enter_account().await,
        };
        if let Err(error) = result {
            self.notice = Some(Notice::Error(format!("{error:#}")));
        }
    }

    async fn enter_database(&mut self) -> anyhow::Result<()> {
        let ready = self.check_database().await;
        match ready {
            Ok(version) => {
                let name = self.db.name()?;
                self.lines.push(format!("PostgreSQL {version} is running."));
                self.lines
                    .push(format!("Secret's database, {name}, is ready."));
            }
            Err(error) => {
                self.lines
                    .push(format!("Secret's database is not ready: {error:#}"));
                self.lines
                    .push("Press Enter to create or update it, using this account:".into());
                self.fields.push(Field::text(
                    "Postgres admin URL",
                    "An account that may create roles and databases. It is not saved.",
                    DEFAULT_ADMIN_URL,
                ));
            }
        }
        Ok(())
    }

    /// Connects as the server would. On success, returns the Postgres version.
    async fn check_database(&mut self) -> anyhow::Result<String> {
        let pool = secret_db::connect(&self.db.app_url).await?;
        let info = secret_db::server_info(&pool).await?;
        if info.bypasses_rls {
            bail!(
                "role {} ignores row-level security; use secret_app",
                info.role
            );
        }
        if !info.pgvector_available {
            bail!("pgvector is missing; run `brew install pgvector`");
        }
        if secret_db::pending_migrations(&pool).await? > 0 {
            bail!("it needs an update");
        }
        let settings = SettingsService::new(pool.clone(), Arc::new(Registry::builtin()));
        self.services = Some(Services {
            auth: AuthService::new(pool.clone(), settings.clone()),
            pool,
            settings,
        });
        Ok(info.version)
    }

    async fn enter_address(&mut self) -> anyhow::Result<()> {
        let settings = &self.services().settings;
        let text = async |key| -> anyhow::Result<String> {
            Ok(settings
                .system(key)
                .await?
                .as_str()
                .unwrap_or("")
                .to_owned())
        };
        let apps = settings.system(keys::APPLE_APP_IDS).await?;
        let apps: Vec<&str> = apps
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let tunnel = text(keys::CLIENT_IP_HEADER).await? == "cf-connecting-ip";
        self.fields = vec![
            Field::text(
                "Public URL",
                "Where people reach Secret, like https://secret.example.com. Keep http://localhost:8420 to use it on this Mac only.",
                text(keys::PUBLIC_URL).await?,
            ),
            Field::text(
                "Passkey domain",
                "Choose carefully: changing this later stops every existing passkey from working.",
                text(keys::PASSKEY_DOMAIN).await?,
            ),
            Field::text(
                "Apple app IDs (optional)",
                "Apps that may use these passkeys: team ID, dot, bundle ID. Separate several with commas.",
                apps.join(", "),
            ),
            Field::yes_no(
                "Behind Cloudflare Tunnel",
                "Space to change. Yes reads visitors' addresses from Cloudflare, so rate limits apply to each person.",
                tunnel,
            ),
        ];
        Ok(())
    }

    /// Makes the master key on first use, as the server would.
    async fn models(&self) -> anyhow::Result<ModelService> {
        let Services { pool, settings, .. } = self.services();
        let vault = secret_models::open_vault(pool, &self.db.key_source()).await?;
        Ok(ModelService::new(pool.clone(), settings.clone(), vault))
    }

    /// The oldest shared endpoint, which is the one this step edits.
    async fn first_endpoint(&self) -> anyhow::Result<Option<Endpoint>> {
        let all = self.models().await?.endpoints(&Actor::CONSOLE).await?;
        Ok(all.into_iter().next())
    }

    async fn enter_endpoint(&mut self) -> anyhow::Result<()> {
        self.lines = vec![
            "Connect a server that follows the OpenAI API, for everyone to use.".into(),
            "This can wait: press Ctrl+N to skip. More can be added through the API.".into(),
        ];
        let existing = self.first_endpoint().await?;
        let has_key = existing.as_ref().is_some_and(|e| e.api_key.is_some());
        let (name, url, is_local) = match existing {
            Some(e) => (e.name, e.base_url, e.is_local),
            None => ("This Mac".into(), "http://localhost:8000/v1".into(), true),
        };
        self.fields = vec![
            Field::text("Name", "What people see.", name),
            Field::text(
                "Address",
                "Up to and including the version, usually /v1.",
                url,
            ),
            Field {
                hidden: true,
                ..Field::text(
                    if has_key {
                        "API key (saved)"
                    } else {
                        "API key"
                    },
                    if has_key {
                        "Leave this empty to keep the saved one."
                    } else {
                        "Stored encrypted. Leave this empty if there is none, or to add it later."
                    },
                    "",
                )
            },
            Field::yes_no(
                "Runs on this Mac",
                "Space to change. Yes lets this Mac's load decide how many chats run at once.",
                is_local,
            ),
        ];
        Ok(())
    }

    async fn submit_endpoint(&mut self) -> anyhow::Result<bool> {
        let value = |i: usize| self.fields[i].value.trim().to_owned();
        let key = Some(value(API_KEY)).filter(|k| !k.is_empty());
        let is_local = value(IS_LOCAL) == "yes";
        let models = self.models().await?;
        let endpoint = match self.first_endpoint().await? {
            None => {
                let new = NewEndpoint {
                    name: value(NAME),
                    base_url: value(BASE_URL),
                    api_key: key,
                    shared: true,
                    is_local,
                    max_concurrent: 4,
                };
                models.add_endpoint(&Actor::CONSOLE, new).await?
            }
            Some(existing) => {
                let changes = EndpointChanges {
                    name: Some(value(NAME)),
                    base_url: Some(value(BASE_URL)),
                    api_key: key.map(Some),
                    is_local: Some(is_local),
                    max_concurrent: None,
                };
                models
                    .change_endpoint(&Actor::CONSOLE, existing.id, changes)
                    .await?
            }
        };
        match models.test_endpoint(&Actor::CONSOLE, endpoint.id).await {
            Ok(_) => self.enter_roles(&models, &endpoint).await?,
            Err(error) => {
                self.notice = Some(Notice::Warning(format!(
                    "Saved, but it does not work yet: {error}. Correct it here, or press Ctrl+N to continue and come back later."
                )));
            }
        }
        Ok(false)
    }

    async fn enter_roles(
        &mut self,
        models: &ModelService,
        endpoint: &Endpoint,
    ) -> anyhow::Result<()> {
        let all = models.models(&Actor::CONSOLE).await?;
        let mut choices = vec![NONE.to_owned()];
        let mut available = all
            .iter()
            .filter(|m| m.endpoint_id == endpoint.id && m.available)
            .peekable();
        if available.peek().is_none() {
            bail!("The server works but offers no models. Load one, then press Enter again.");
        }
        choices.extend(available.map(|m| m.name.clone()));
        let able = |capability: &str| {
            let able = all.iter().filter(|m| {
                m.endpoint_id == endpoint.id
                    && m.available
                    && m.capabilities.iter().any(|c| c == capability)
            });
            let names = able.map(|m| m.name.clone());
            [NONE.to_owned()]
                .into_iter()
                .chain(names)
                .collect::<Vec<_>>()
        };
        let assigned = async |role| -> anyhow::Result<String> {
            let ids = models.role(&Actor::CONSOLE, role, true).await?;
            let first = all.iter().find(|m| Some(&m.id) == ids.first());
            let name = first.map_or(NONE, |m| &m.name);
            Ok(name.to_owned())
        };
        let metric = self.services().settings.system(keys::QUEUE_METRIC).await?;
        let fields = vec![
            Field::choice(
                "Chat model",
                "Space for the next one, or type its first letter. Answers people by default.",
                assigned(Role::Chat).await?,
                choices.clone(),
            ),
            Field::choice(
                "Utility model",
                "Writes titles and summaries, so a small, fast one is best. Without one, titles are the first words.",
                assigned(Role::Utility).await?,
                choices,
            ),
            Field::choice(
                "Embedding model",
                "Finds memories by meaning. Without one, they are found by their words only.",
                assigned(Role::Embeddings).await?,
                able("embeddings"),
            ),
            Field::choice(
                "Reranking model",
                "Puts the most relevant memories first. Optional.",
                assigned(Role::Reranking).await?,
                able("reranking"),
            ),
            Field::choice(
                "Load that limits local chats",
                "Another local chat waits if this would pass 100%. Highest is the safest; gpu allows more at once.",
                metric.as_str().unwrap_or("highest"),
                ["highest", "gpu", "memory", "cpu"],
            ),
        ];
        self.lines = vec![format!(
            "{} works. Choose what its models do.",
            endpoint.name
        )];
        self.fields = fields;
        self.focus = 0;
        self.notice = None;
        self.assigning = true;
        Ok(())
    }

    async fn submit_roles(&mut self) -> anyhow::Result<bool> {
        let models = self.models().await?;
        let endpoint = self.first_endpoint().await?;
        let all = models.models(&Actor::CONSOLE).await?;
        let roles = [
            (CHAT, Role::Chat),
            (UTILITY, Role::Utility),
            (EMBEDDINGS, Role::Embeddings),
            (RERANKING, Role::Reranking),
        ];
        for (field, role) in roles {
            let name = &self.fields[field].value;
            let chosen = all.iter().find(|m| {
                m.name == *name && Some(m.endpoint_id) == endpoint.as_ref().map(|e| e.id)
            });
            let mut ids = models.role(&Actor::CONSOLE, role, true).await?;
            match chosen {
                // Only the first choice is shown here, so keep the others.
                Some(model) if ids.first() != Some(&model.id) => {
                    ids.retain(|id| *id != model.id);
                    if !ids.is_empty() {
                        ids.remove(0);
                    }
                    ids.insert(0, model.id);
                }
                None if name == NONE => ids.clear(),
                _ => continue,
            }
            models.set_role(&Actor::CONSOLE, role, &ids, true).await?;
        }
        let metric = json!(self.fields[METRIC].value);
        let settings = &self.services().settings;
        settings
            .set(
                &Actor::CONSOLE,
                &Target::SYSTEM,
                keys::QUEUE_METRIC,
                Some(metric),
                true,
            )
            .await?;
        Ok(true)
    }

    async fn sandbox_image(&self) -> anyhow::Result<String> {
        let image = self.services().settings.system(keys::SANDBOX_IMAGE).await?;
        Ok(image.as_str().unwrap_or_default().to_owned())
    }

    async fn enter_code(&mut self) -> anyhow::Result<()> {
        let sandbox = Sandboxes::check(&self.sandbox_image().await?).await;
        let access = self.manager.mac_access(false);
        let settings = &self.services().settings;
        let on = async |key| anyhow::Ok(settings.system(key).await? == json!(true));
        self.fields = vec![
            Field::yes_no(
                "Set up the sandbox now",
                "Space to change. Downloads about half a gigabyte the first time, which can take some minutes.",
                sandbox.is_err(),
            ),
            Field::yes_no(
                "Internet in the sandbox",
                "Lets sandboxed code reach public websites, but never this Mac or its network.",
                on(keys::SANDBOX_INTERNET).await?,
            ),
            Field::yes_no(
                "Sandbox for admins too",
                "No runs admins' code on this Mac, with everything you can do. It asks each time unless told otherwise.",
                on(keys::USE_SANDBOX).await?,
            ),
            Field::yes_no(
                "Ask macOS for access now",
                "To Calendar and Reminders, for code that runs on this Mac. macOS will show its own questions.",
                false,
            ),
        ];
        self.lines = vec![
            "The assistant can run commands and Python. For users who are not admins, that happens in a sandbox.".into(),
            match sandbox {
                Ok(()) => "The sandbox is ready.".into(),
                Err(error) => format!("The sandbox is not ready: {error}."),
            },
            match access {
                Ok(access) => access,
                Err(error) => format!("Could not check access to Calendar and Reminders: {error:#}"),
            },
        ];
        Ok(())
    }

    async fn submit_code(&mut self) -> anyhow::Result<bool> {
        let yes = |i: usize| self.fields[i].value == "yes";
        let changes = [
            (keys::SANDBOX_INTERNET, yes(INTERNET)),
            (keys::USE_SANDBOX, yes(ALWAYS_SANDBOX)),
        ];
        let (set_up, ask) = (yes(SANDBOX), yes(MAC_ACCESS));
        let settings = &self.services().settings;
        for (key, value) in changes {
            // Only what is changed, so that defaults stay defaults.
            if settings.system(key).await? != json!(value) {
                settings
                    .set(
                        &Actor::CONSOLE,
                        &Target::SYSTEM,
                        key,
                        Some(json!(value)),
                        true,
                    )
                    .await?;
            }
        }
        if set_up {
            let image = self.sandbox_image().await?;
            Sandboxes::set_up(&image).await?;
            Sandboxes::check(&image).await?;
        }
        if ask {
            self.manager.mac_access(true)?;
        }
        if set_up || ask {
            // Show what came of it before moving on.
            self.enter(CODE).await;
            self.notice = Some(Notice::Info("Done. Press Enter to continue.".into()));
            return Ok(false);
        }
        Ok(true)
    }

    async fn enter_extras(&mut self) -> anyhow::Result<()> {
        let settings = &self.services().settings;
        let text = async |key| {
            anyhow::Ok(
                settings
                    .system(key)
                    .await?
                    .as_str()
                    .unwrap_or("")
                    .to_owned(),
            )
        };
        let fields = vec![
            Field::text(
                "Key file from Apple (.p8)",
                "For push notifications. Stored encrypted. Leave this empty to add it later or keep the saved one.",
                "",
            ),
            Field::text(
                "Key ID",
                "Empty takes it from the name of the file.",
                text(keys::APNS_KEY_ID).await?,
            ),
            Field::text(
                "Team ID",
                "Of your Apple developer account.",
                text(keys::APNS_TEAM_ID).await?,
            ),
            Field::text(
                "Topic",
                "The bundle ID of your app.",
                text(keys::APNS_TOPIC).await?,
            ),
        ];
        self.lines = vec!["All of this is optional. Off is fine until you need it.".into()];
        let all = doctor::extras(&self.db).await?;
        let (ready, off): (Vec<_>, Vec<_>) = all.into_iter().partition(|e| e.problem.is_none());
        let ready: Vec<&str> = ready.iter().map(|e| e.name).collect();
        if !ready.is_empty() {
            self.lines.push(format!("Ready: {}.", ready.join(", ")));
        }
        for extra in off {
            let why = extra.problem.unwrap_or_default();
            self.lines
                .push(format!("Off: {}, because {why}.", extra.name));
        }
        self.lines.push(
            "People connect their own GitHub and Tangled accounts later, in their app.".into(),
        );
        self.fields = fields;
        Ok(())
    }

    async fn submit_extras(&mut self) -> anyhow::Result<bool> {
        let value = |i: usize| self.fields[i].value.trim().to_owned();
        let file = value(KEY_FILE);
        let file = match (file.strip_prefix("~/"), std::env::home_dir()) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => file.into(),
        };
        let has_file = !file.as_os_str().is_empty();
        let mut key_id = value(KEY_ID);
        if key_id.is_empty()
            && let Some(id) = push::key_id(&file)
        {
            key_id = id.to_owned();
        }
        let Services { settings, pool, .. } = self.services();
        let changes = [
            (keys::APNS_KEY_ID, key_id),
            (keys::APNS_TEAM_ID, value(TEAM_ID)),
            (keys::APNS_TOPIC, value(TOPIC)),
        ];
        for (key, value) in &changes {
            let def = settings.registry().get(key).expect("a built-in setting");
            if let Err(expected) = def.kind.validate(&json!(value)) {
                bail!("{key} must be {expected}");
            }
        }
        if has_file {
            let text = std::fs::read_to_string(&file);
            let text = text.with_context(|| format!("could not read {}", file.display()))?;
            let vault = secret_models::open_vault(pool, &self.db.key_source()).await?;
            secret_core::set_push_key(pool, &vault, &Actor::CONSOLE, Some(&text)).await?;
        }
        for (key, value) in changes {
            if settings.system(key).await? != json!(value) {
                let set = settings.set(
                    &Actor::CONSOLE,
                    &Target::SYSTEM,
                    key,
                    Some(json!(value)),
                    true,
                );
                set.await?;
            }
        }
        Ok(true)
    }

    fn enter_service(&mut self) {
        self.lines = if self.manager.is_installed() {
            vec![
                "Secret is installed as a background service.".into(),
                "Press Enter to reinstall it with the current program and restart it, or S to skip.".into(),
            ]
        } else {
            vec![
                "Secret can run in the background and start when you log in.".into(),
                "Press Enter to install it, or S to skip and run `secret serve` yourself.".into(),
            ]
        };
        self.lines.push(String::new());
        self.lines
            .push(format!("Log file: {}", self.manager.log_file().display()));
    }

    async fn enter_account(&mut self) -> anyhow::Result<()> {
        let services = self.services();
        let url = services.settings.system(keys::PUBLIC_URL).await?;
        let url = url.as_str().unwrap_or("").to_owned();
        self.lines = match services.auth.new_setup_code().await? {
            SetupCode::NotNeeded => vec![
                "The admin account already exists, so setup is complete.".into(),
                format!("Others can sign up at {url}/register and wait for approval."),
                "Lost your passkeys? Run `secret users recover <handle>`.".into(),
            ],
            SetupCode::New(code) => vec![
                "Open this address in a browser and create your passkey:".into(),
                String::new(),
                format!("{url}/register#code={code}"),
                String::new(),
                format!("Setup code: {code}"),
                "It works once, for 24 hours. The first account becomes the admin.".into(),
            ],
        };
        if !url.starts_with("http://localhost") {
            self.lines.push(String::new());
            self.lines.push(format!(
                "{url} must already lead to Secret on this machine, for example through Cloudflare Tunnel. Once you have signed in, the assistant can change a tunnel that already runs here."
            ));
        }
        self.farewell = self.lines.clone();
        Ok(())
    }

    pub async fn handle(&mut self, key: KeyEvent) -> Flow {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return Flow::Finished,
            KeyCode::Char('c') if control => return Flow::Finished,
            KeyCode::Enter if self.step == STEPS.len() - 1 => return Flow::Finished,
            KeyCode::Enter => self.submit().await,
            KeyCode::Left if control && self.step > 0 => self.enter(self.step - 1).await,
            KeyCode::Char('b') if control && self.step > 0 => self.enter(self.step - 1).await,
            KeyCode::Char('n') if control && matches!(self.step, MODELS | CODE | EXTRAS) => {
                self.enter(self.step + 1).await;
            }
            KeyCode::Char('s' | 'S') if self.step == SERVICE && !control => {
                self.enter(ACCOUNT).await;
            }
            KeyCode::Tab | KeyCode::Down if !self.fields.is_empty() => {
                self.focus = (self.focus + 1) % self.fields.len();
            }
            KeyCode::BackTab | KeyCode::Up if !self.fields.is_empty() => {
                self.focus = (self.focus + self.fields.len() - 1) % self.fields.len();
            }
            KeyCode::Char('u') if control => self.edit(String::clear),
            KeyCode::Char(c) if !control => match self.fields.get_mut(self.focus) {
                Some(field) if !field.choices.is_empty() => {
                    self.notice = None;
                    field.next_choice(Some(c).filter(|c| *c != ' '));
                }
                _ => self.edit(|value| value.push(c)),
            },
            KeyCode::Backspace => self.edit(|value| {
                value.pop();
            }),
            _ => {}
        }
        Flow::Continue
    }

    fn edit(&mut self, change: impl FnOnce(&mut String)) {
        let host = |url: &str| Url::parse(url).ok()?.host_str().map(str::to_owned);
        let Some(field) = self.fields.get_mut(self.focus) else {
            return;
        };
        self.notice = None;
        if !field.choices.is_empty() {
            return;
        }
        let before = field.value.clone();
        change(&mut field.value);
        // The domain follows the URL until it is given a value of its own.
        if self.step == ADDRESS && self.focus == URL {
            let new = host(&self.fields[URL].value);
            let domain = &mut self.fields[DOMAIN].value;
            if host(&before).is_none_or(|old| old == *domain) || domain.is_empty() {
                *domain = new.unwrap_or_default();
            }
        }
    }

    async fn submit(&mut self) {
        let result = match self.step {
            DATABASE => self.submit_database().await,
            ADDRESS => self.submit_address().await,
            MODELS if self.assigning => self.submit_roles().await,
            MODELS => self.submit_endpoint().await,
            CODE => self.submit_code().await,
            EXTRAS => self.submit_extras().await,
            _ => self.submit_service().await,
        };
        match result {
            Ok(true) => self.enter(self.step + 1).await,
            Ok(false) => {}
            Err(error) => self.notice = Some(Notice::Error(format!("{error:#}"))),
        }
    }

    /// These return whether to move on.
    async fn submit_database(&mut self) -> anyhow::Result<bool> {
        let Some(field) = self.fields.first() else {
            return Ok(self.services.is_some());
        };
        let admin_url = field.value.trim().to_owned();
        self.db.prepare(&admin_url).await?;
        self.enter(0).await;
        if self.fields.is_empty() {
            self.notice = Some(Notice::Info("Done. Press Enter to continue.".into()));
        }
        Ok(false)
    }

    async fn submit_address(&mut self) -> anyhow::Result<bool> {
        let value = |i: usize| self.fields[i].value.trim().to_owned();
        let url = value(URL).trim_end_matches('/').to_owned();
        let domain = value(DOMAIN);
        let apps: Vec<String> = value(APPS)
            .split([',', ' '])
            .filter(|s| !s.is_empty())
            .map(Into::into)
            .collect();
        let header = if value(TUNNEL) == "yes" {
            "cf-connecting-ip"
        } else {
            "none"
        };
        let changes = [
            (keys::PUBLIC_URL, json!(url)),
            (keys::PASSKEY_DOMAIN, json!(domain)),
            (keys::APPLE_APP_IDS, json!(apps)),
            (keys::CLIENT_IP_HEADER, json!(header)),
        ];

        // Everything is checked before anything is stored.
        let services = self.services();
        for (key, value) in &changes {
            let def = services
                .settings
                .registry()
                .get(key)
                .expect("a built-in setting");
            if let Err(expected) = def.kind.validate(value) {
                bail!("{key} must be {expected}");
            }
        }
        let host = Url::parse(&url)?.host_str().unwrap_or("").to_owned();
        if host != domain && !host.ends_with(&format!(".{domain}")) {
            bail!("The passkey domain must be {host} or a parent of it.");
        }
        let (_, stranded) = services.auth.count_passkeys(&domain).await?;
        let current = services.settings.system(keys::PASSKEY_DOMAIN).await?;
        if stranded > 0
            && current != json!(domain)
            && self.accepted_domain.as_ref() != Some(&domain)
        {
            self.notice = Some(Notice::Warning(format!(
                "{stranded} existing passkey(s) will stop working on {domain}. Press Enter again to change it anyway, or Esc to leave it."
            )));
            self.accepted_domain = Some(domain);
            return Ok(false);
        }
        for (key, value) in changes {
            // The person at this terminal is the confirmation.
            services
                .settings
                .set(&Actor::CONSOLE, &Target::SYSTEM, key, Some(value), true)
                .await?;
        }
        Ok(true)
    }

    async fn submit_service(&mut self) -> anyhow::Result<bool> {
        self.manager.install(&self.db)?;
        Ok(true)
    }

    pub fn draw(&self, frame: &mut Frame, busy: bool) {
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .horizontal_margin(2)
        .vertical_margin(1)
        .areas(frame.area());

        let mut steps = Vec::new();
        for (i, name) in STEPS.iter().enumerate() {
            let label = format!("{}. {name}", i + 1);
            steps.push(if i == self.step {
                label.bold()
            } else {
                label.dim()
            });
            steps.push(Span::raw("   "));
        }
        frame.render_widget(
            Paragraph::new(vec![Line::from("Set up Secret".bold()), Line::from(steps)]),
            header,
        );

        let mut text: Vec<Line> = self.lines.iter().map(|l| Line::from(l.as_str())).collect();
        if !text.is_empty() && !self.fields.is_empty() {
            text.push(Line::default());
        }
        let mut cursor = None;
        for (i, field) in self.fields.iter().enumerate() {
            let focused = i == self.focus;
            let marker = if focused { "> " } else { "  " };
            let label = format!("{marker}{}: ", field.label);
            let value = field.shown();
            if focused && field.choices.is_empty() {
                cursor = Some((text.len(), label.chars().count() + value.chars().count()));
            }
            let label = if focused { label.bold() } else { label.into() };
            text.push(Line::from(vec![label, Span::raw(value)]));
            if focused {
                text.push(Line::from(format!("  {}", field.help).dim()));
            }
        }
        if let Some(notice) = &self.notice {
            let (prefix, message, color) = match notice {
                Notice::Info(m) => ("", m, Color::Green),
                Notice::Warning(m) => ("Warning: ", m, Color::Yellow),
                Notice::Error(m) => ("Error: ", m, Color::Red),
            };
            text.push(Line::default());
            text.push(Line::styled(
                format!("{prefix}{message}"),
                Style::new().fg(color),
            ));
        }
        // On a small screen, what just happened matters more than the top.
        let all = Paragraph::new(text.clone()).wrap(Wrap { trim: false });
        let hidden = match self.notice {
            Some(_) => (all.line_count(body.width) as u16).saturating_sub(body.height),
            None => 0,
        };
        // Lines above the focused field may wrap, so measure them.
        if let Some((line, column)) = cursor {
            let above = Paragraph::new(text[..line].to_vec()).wrap(Wrap { trim: false });
            let y = body.y
                + above.line_count(body.width) as u16
                + (column / usize::from(body.width.max(1))) as u16;
            let x = body.x + (column % usize::from(body.width.max(1))) as u16;
            if y >= body.y + hidden && y - hidden < body.bottom() && !busy {
                frame.set_cursor_position(Position::new(x, y - hidden));
            }
        }
        frame.render_widget(all.scroll((hidden, 0)), body);

        let keys = match (busy, self.step) {
            (true, _) => "Working…",
            (_, DATABASE) => "Enter continue   Esc quit",
            (_, MODELS | CODE | EXTRAS) => {
                "Enter save   Tab next field   Ctrl+N skip   Ctrl+B back   Esc quit"
            }
            (_, ADDRESS) => "Enter save   Tab next field   Ctrl+U clear   Ctrl+B back   Esc quit",
            (_, SERVICE) => "Enter install   S skip   Ctrl+B back   Esc quit",
            _ => "Enter finish   Ctrl+B back",
        };
        frame.render_widget(Paragraph::new(keys.dim()), footer);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::rc::Rc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use secret_auth::testing::Device;
    use secret_db::testing::TestDb;
    use secret_models::testing::{KEY, MockServer};

    use super::*;

    struct FakeManager(Rc<Cell<u32>>);

    impl ServiceManager for FakeManager {
        fn is_installed(&self) -> bool {
            self.0.get() > 0
        }
        fn install(&self, _: &Database) -> anyhow::Result<()> {
            self.0.set(self.0.get() + 1);
            Ok(())
        }
        fn uninstall(&self) -> anyhow::Result<()> {
            unreachable!()
        }
        fn stop(&self) -> anyhow::Result<()> {
            unreachable!()
        }
        fn start(&self) -> anyhow::Result<()> {
            unreachable!()
        }
        fn log_file(&self) -> PathBuf {
            "/log".into()
        }
        fn mac_access(&self, _: bool) -> anyhow::Result<String> {
            Ok("Calendar: allowed.".into())
        }
    }

    struct Driver {
        app: Onboarding,
        installs: Rc<Cell<u32>>,
        /// Holds the test's own master key.
        folder: PathBuf,
    }

    impl Drop for Driver {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    fn db_name(db: &TestDb) -> &str {
        db.app_url.rsplit('/').next().unwrap()
    }

    impl Driver {
        async fn new(db: &TestDb) -> Driver {
            let installs = Rc::new(Cell::new(0));
            let folder = std::env::temp_dir().join(format!("secret-onboard-{}", db_name(db)));
            let database =
                Database::for_test(&db.app_url, &db.owner_url, folder.join("config.json"));
            let mut app = Onboarding::new(database, Box::new(FakeManager(installs.clone())));
            app.enter(0).await;
            Driver {
                app,
                installs,
                folder,
            }
        }

        async fn control(&mut self, c: char) {
            let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
            self.app.handle(key).await;
        }

        async fn press(&mut self, code: KeyCode) -> Flow {
            self.app.handle(KeyEvent::from(code)).await
        }

        /// Replaces the focused field.
        async fn fill(&mut self, text: &str) {
            self.control('u').await;
            for c in text.chars() {
                self.press(KeyCode::Char(c)).await;
            }
        }

        fn screen(&self) -> String {
            let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
            terminal.draw(|frame| self.app.draw(frame, false)).unwrap();
            let buffer = terminal.backend().buffer();
            let rows = buffer.content.chunks(100);
            rows.map(|row| {
                row.iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
                    + "\n"
            })
            .collect()
        }

        fn expect(&self, text: &str) {
            let screen = self.screen();
            assert!(screen.contains(text), "expected {text:?} in:\n{screen}");
        }
    }

    #[tokio::test]
    async fn a_first_run_goes_from_nothing_to_a_setup_code() {
        let db = TestDb::unmigrated().await;
        let mut d = Driver::new(&db).await;
        d.expect("is not ready");
        d.expect("Postgres admin URL");
        let admin = std::env::var("SECRET_TEST_ADMIN_URL");
        d.fill(admin.as_deref().unwrap_or(DEFAULT_ADMIN_URL)).await;
        d.press(KeyCode::Enter).await;
        d.expect("Done. Press Enter to continue.");
        d.press(KeyCode::Enter).await;

        // The domain follows the URL.
        d.expect("> Public URL: http://localhost:8420");
        d.fill("https://secret.example.com").await;
        d.expect("Passkey domain: secret.example.com");
        d.press(KeyCode::Tab).await;
        d.fill("other.com").await;
        d.press(KeyCode::Enter).await;
        d.expect("Error: The passkey domain must be secret.example.com or a parent of it.");
        d.fill("secret.example.com").await;
        d.press(KeyCode::Tab).await;
        d.fill("com.example.secret").await;
        d.press(KeyCode::Enter).await;
        d.expect("Error: auth.apple_app_ids must be");
        d.fill("ABCDE12345.com.example.secret").await;
        d.press(KeyCode::Tab).await;
        d.press(KeyCode::Char(' ')).await;
        d.expect("> Behind Cloudflare Tunnel: yes");
        d.press(KeyCode::Enter).await;
        d.expect("Connect a server");
        d.control('n').await;
        // The sandbox may be ready on this machine, or not.
        d.expect("> Set up the sandbox now: ");
        d.expect("Calendar: allowed.");
        if d.screen().contains("sandbox now: yes") {
            d.press(KeyCode::Char(' ')).await;
        }
        d.press(KeyCode::Tab).await;
        d.press(KeyCode::Char(' ')).await;
        d.expect("> Internet in the sandbox: no");
        d.press(KeyCode::Enter).await;

        d.expect("Off: Push notifications, because the key, apns.key_id");
        d.expect("> Key file from Apple (.p8):");
        let key = d.folder.join("AuthKey_ABC123DEFG.p8");
        d.fill(key.to_str().unwrap()).await;
        d.press(KeyCode::Enter).await;
        d.expect("Error: could not read");
        std::fs::write(&key, secret_push::TEST_KEY).unwrap();
        d.press(KeyCode::Enter).await;
        d.control('b').await;
        d.expect("Key ID: ABC123DEFG");
        d.expect("because apns.team_id, apns.topic not set");
        d.press(KeyCode::Enter).await;

        d.expect("start when you log in");
        d.press(KeyCode::Enter).await;
        assert_eq!(d.installs.get(), 1);
        d.expect("https://secret.example.com/register#code=");
        d.expect("must already lead to Secret on this machine");
        assert!(d.app.farewell.iter().any(|l| l.starts_with("Setup code: ")));
        assert!(d.press(KeyCode::Enter).await == Flow::Finished);

        let settings = SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()));
        let stored = settings.system(keys::APPLE_APP_IDS).await.unwrap();
        assert_eq!(stored, json!(["ABCDE12345.com.example.secret"]));
        let internet = settings.system(keys::SANDBOX_INTERNET).await.unwrap();
        assert_eq!(internet, json!(false));
        let header = settings.system(keys::CLIENT_IP_HEADER).await.unwrap();
        assert_eq!(header, json!("cf-connecting-ip"));
    }

    #[tokio::test]
    async fn running_it_again_keeps_everything_and_warns_before_breaking_passkeys() {
        let db = TestDb::new().await;
        let mut d = Driver::new(&db).await;
        d.expect("is ready");
        for _ in 0..2 {
            d.press(KeyCode::Enter).await;
        }
        for _ in 0..3 {
            d.control('n').await;
        }
        d.press(KeyCode::Char('s')).await;
        assert_eq!(d.installs.get(), 0);
        let code = d.app.farewell[4]
            .strip_prefix("Setup code: ")
            .unwrap()
            .to_owned();
        let auth = d.app.services().auth.clone();
        let (id, challenge) = auth
            .start_sign_up("alice", None, Some(&code))
            .await
            .unwrap();
        let answer = Device::new("http://localhost:8420").register(challenge);
        auth.finish_sign_up(id, &answer, "").await.unwrap();

        let mut d = Driver::new(&db).await;
        d.press(KeyCode::Enter).await;
        d.fill("https://secret.example.com").await;
        d.press(KeyCode::Enter).await;
        d.expect("Warning: 1 existing passkey(s) will stop working");
        let settings = &d.app.services().settings;
        assert_eq!(
            settings.system(keys::PASSKEY_DOMAIN).await.unwrap(),
            json!("localhost")
        );
        d.press(KeyCode::Enter).await;
        for _ in 0..3 {
            d.control('n').await;
        }
        d.press(KeyCode::Char('s')).await;
        d.expect("The admin account already exists");
    }

    #[tokio::test]
    async fn a_model_server_can_be_added_before_its_key_is_known() {
        let (db, mock) = (TestDb::new().await, MockServer::start().await);
        let mut d = Driver::new(&db).await;
        for _ in 0..2 {
            d.press(KeyCode::Enter).await;
        }
        d.press(KeyCode::Tab).await;
        d.fill("nonsense").await;
        d.press(KeyCode::Enter).await;
        d.expect("Error: base_url must be a full address");
        d.fill(&mock.url).await;
        d.press(KeyCode::Enter).await;
        d.expect("Warning: Saved, but it does not work yet: the model server refused the API key");
        for _ in 0..3 {
            d.control('n').await;
        }
        d.expect("start when you log in");

        // Later, with the key.
        d.control('b').await;
        d.control('b').await;
        d.control('b').await;
        d.expect(&mock.url);
        d.press(KeyCode::Tab).await;
        d.press(KeyCode::Tab).await;
        d.fill(KEY).await;
        d.expect("API key: •••");
        assert!(!d.screen().contains(KEY));
        d.press(KeyCode::Enter).await;
        d.expect("> Chat model: none");
        d.press(KeyCode::Char('e')).await;
        d.expect("> Chat model: echo");
        d.press(KeyCode::Tab).await;
        d.press(KeyCode::Char('n')).await;
        d.expect("> Utility model: namer");
        d.press(KeyCode::Tab).await;
        d.press(KeyCode::Char('t')).await;
        d.expect("> Embedding model: text-embed");
        d.press(KeyCode::Tab).await;
        d.press(KeyCode::Tab).await;
        d.press(KeyCode::Char(' ')).await;
        d.expect("> Load that limits local chats: gpu");
        d.press(KeyCode::Enter).await;
        d.expect("Set up the sandbox now");

        let models = d.app.models().await.unwrap();
        let everyone = Actor::user(db.add_user("bob").await);
        let chat = models
            .candidates(&everyone, Role::Chat, None)
            .await
            .unwrap();
        let target = models.target(&everyone, chat[0]).await.unwrap();
        assert_eq!((target.model.as_str(), target.is_local), ("echo", true));
        let embeddings = models.candidates(&everyone, Role::Embeddings, None);
        assert_eq!(embeddings.await.unwrap().len(), 1);
        let metric = d.app.services().settings.system(keys::QUEUE_METRIC).await;
        assert_eq!(metric.unwrap(), json!("gpu"));

        // Going through again changes nothing.
        d.control('b').await;
        d.expect("API key (saved):");
        d.press(KeyCode::Enter).await;
        d.expect("> Chat model: echo");
        d.expect("Utility model: namer");
    }

    #[tokio::test]
    async fn narrow_terminals_do_not_break_it() {
        let db = TestDb::new().await;
        let mut d = Driver::new(&db).await;
        d.press(KeyCode::Enter).await;
        for (width, height) in [(20, 8), (1, 1), (40, 3)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| d.app.draw(frame, false)).unwrap();
        }
    }
}
