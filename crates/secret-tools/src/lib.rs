//! Things the assistant can do. Each tool acts with the rights of the user
//! it is working for, and only within the chat's profile.

mod artifacts;
pub mod ask;
pub mod browser;
pub mod calendar;
mod chat;
pub mod claude_code;
mod commands;
mod custom;
pub mod dictionary;
mod documents;
pub mod email;
mod eventkit;
pub mod mcp;
mod memory;
mod notify;
pub mod programs;
pub mod reminders;
mod run;
pub mod schedules;
pub mod secrets;
pub mod services;
mod settings;
pub mod shares;
mod skills;
pub mod tangled;
mod transfer;
pub mod tunnel;
mod web;
pub mod webhooks;

pub use browser::Browsers;
pub use commands::{Commands, Place};
pub use custom::{NewCustomTool, save as save_custom_tool};
pub use dictionary::NewWord;
pub use mcp::{McpServers, McpTool, NewMcpServer};
pub use programs::Programs;
pub use schedules::{NewSchedule, When};
pub use secrets::NewSecret;
pub use skills::{NewSkill, available as available_skills, save as save_skill};
pub use tangled::Tangled;
pub use tunnel::Tunnel;

use std::collections::HashMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use jsonschema::Validator;
use secret_db::execution::{self as store, CustomTool, ToolPolicy};
use secret_db::secrets::Secret;
use secret_db::{DbError, PgPool, begin};
use secret_files::Files;
use secret_memory::{MemoryError, MemoryService, Space};
use secret_models::ToolSpec;
use secret_settings::{SettingsService, keys};
use secret_types::Actor;
use secret_vault::Vault;
use secret_web::Web;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Notify;
use uuid::Uuid;

/// Who is asking, and from where.
#[derive(Clone)]
pub struct ToolContext {
    pub pool: PgPool,
    pub memory: MemoryService,
    pub settings: SettingsService,
    pub tools: Toolbox,
    pub actor: Actor,
    pub space: Space,
    pub profile_id: Option<Uuid>,
    /// `None` when a tool is tried outside of any chat.
    pub chat_id: Option<Uuid>,
    /// The answer being written.
    pub message_id: Option<Uuid>,
    pub uses_memory: bool,
    /// The built-in tools this profile may use, or `None` for all.
    pub allowed: Option<Vec<String>>,
    /// The skills this profile may use, or `None` for all.
    pub skills: Option<Vec<String>>,
    /// The MCP servers this profile may use, or `None` for all.
    pub mcp_servers: Option<Vec<String>>,
    pub place: Place,
    /// The user has approved this very call.
    pub confirmed: bool,
    /// Called after each tool, as it may have changed anything.
    pub changed: Arc<dyn Fn() + Send + Sync>,
}

/// Why a tool did not do what was asked.
pub enum ToolError {
    /// Shown to the model, which can try again.
    Said(String),
    /// Logged, and not shown.
    Internal(String),
}

impl From<DbError> for ToolError {
    fn from(error: DbError) -> Self {
        ToolError::Internal(error.to_string())
    }
}

impl From<MemoryError> for ToolError {
    fn from(error: MemoryError) -> Self {
        match error {
            MemoryError::Db(e) => e.into(),
            other => ToolError::Said(other.to_string()),
        }
    }
}

type Answer<'a> = Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>>;

struct Tool {
    name: &'static str,
    description: &'static str,
    /// Properties of the arguments, as JSON Schema.
    properties: Value,
    required: &'static [&'static str],
    /// Reads or writes memory, so chats without memory do not get it.
    uses_memory: bool,
    /// Not available to code, which could otherwise start more code without
    /// end.
    runs_code: bool,
    check: fn(&ToolContext, &Value) -> Check,
    run: for<'a> fn(&'a ToolContext, Value) -> Answer<'a>,
}

/// Whether a tool may be used without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Policy {
    // From lenient to strict.
    Allow,
    Ask,
    Deny,
}

impl Policy {
    pub fn parse(s: &str) -> Option<Policy> {
        match s {
            "allow" => Some(Policy::Allow),
            "ask" => Some(Policy::Ask),
            "deny" => Some(Policy::Deny),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Policy::Allow => "allow",
            Policy::Ask => "ask",
            Policy::Deny => "deny",
        }
    }
}

/// What a tool says about one particular use of it.
struct Check {
    /// If the user has made no rule.
    default: Policy,
    /// Whatever the rules say.
    always_ask: bool,
    /// Shown to the user. An approval holds only for the same reason, so it
    /// must name all that matters besides the arguments.
    reason: String,
}

impl Check {
    fn free(_: &ToolContext, _: &Value) -> Check {
        Check {
            default: Policy::Allow,
            always_ask: false,
            reason: "You asked to be asked about this tool.".into(),
        }
    }
}

/// The stricter of the user's and the profile's rule wins. A rule for the
/// chat may lift the need to ask, but not a ban.
fn policy(rules: &[ToolPolicy], tool: &str, default: Policy) -> Policy {
    let of = |chat: bool| {
        let rules = rules
            .iter()
            .filter(|r| r.tool == tool && r.chat_id.is_some() == chat);
        // A rule that cannot be read is not a reason to be lenient.
        rules
            .map(|r| Policy::parse(&r.policy).unwrap_or(Policy::Deny))
            .max()
    };
    let general = of(false).unwrap_or(default);
    match of(true) {
        Some(_) if general == Policy::Deny => Policy::Deny,
        Some(chat) => chat,
        None => general,
    }
}

/// The arguments have been checked against the schema, but a schema cannot
/// express everything that a type can.
fn arguments<T: DeserializeOwned>(value: Value) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|e| ToolError::Said(format!("wrong arguments: {e}")))
}

/// Cheap to clone.
#[derive(Clone)]
pub struct Toolbox(Arc<Inner>);

struct Inner {
    tools: Vec<(Tool, ToolSpec, Validator)>,
    commands: Commands,
    files: Files,
    web: Web,
    mcp: McpServers,
    browsers: Browsers,
    vault: Vault,
    services_changed: Notify,
    programs: Programs,
    tangled: Tangled,
}

/// The tools a chat has right now.
pub struct Offer {
    pub specs: Vec<ToolSpec>,
    custom: HashMap<String, CustomTool>,
    mcp: HashMap<String, McpTool>,
    /// There are too many to list these.
    pub hidden: Vec<McpTool>,
    rules: Vec<ToolPolicy>,
    secrets: Vec<Secret>,
}

/// What came of a call.
pub struct Outcome {
    pub ok: bool,
    pub content: String,
}

/// A call that makes sense and is not forbidden.
pub struct Prepared<'a> {
    kind: Kind<'a>,
    arguments: Value,
    /// Why the user has to approve it first, if they do.
    pub ask: Option<String>,
    /// The user has to answer these, instead of anything being run.
    pub questions: Option<Value>,
}

enum Kind<'a> {
    BuiltIn(&'a Tool),
    Custom(&'a CustomTool),
    Mcp(&'a McpTool),
}

/// The longest output given to a model, in characters.
const MAX_OUTPUT: usize = 20_000;

fn outcome(name: &str, result: Result<String, ToolError>) -> Outcome {
    let (ok, content) = match result {
        Ok(content) => (true, content),
        Err(ToolError::Said(content)) => (false, content),
        Err(ToolError::Internal(error)) => {
            tracing::error!(%error, tool = name, "a tool failed");
            let content = "This tool failed because of an internal problem.";
            (false, content.into())
        }
    };
    Outcome {
        ok,
        content: shorten(content),
    }
}

fn check_arguments(validator: &Validator, arguments: &Value) -> Result<(), ToolError> {
    let problems: Vec<String> = validator
        .iter_errors(arguments)
        .take(5)
        .map(|e| match e.instance_path().as_str() {
            "" => e.to_string(),
            path => format!("{path}: {e}"),
        })
        .collect();
    if problems.is_empty() {
        return Ok(());
    }
    Err(ToolError::Said(format!(
        "Wrong arguments: {}",
        problems.join("; ")
    )))
}

impl Toolbox {
    /// `data` is where output and users' files are kept.
    pub fn new(pool: PgPool, settings: SettingsService, vault: Vault, data: PathBuf) -> Toolbox {
        let prepare = |tool: Tool| {
            let parameters = json!({
                "type": "object", "properties": tool.properties,
                "required": tool.required, "additionalProperties": false,
            });
            let validator = jsonschema::validator_for(&parameters).expect("a valid schema");
            let spec = ToolSpec {
                name: tool.name.into(),
                description: tool.description.into(),
                parameters,
            };
            (tool, spec, validator)
        };
        let tools = [
            memory::tools(),
            chat::tools(),
            ask::tools(),
            artifacts::tools(),
            documents::tools(),
            run::tools(),
            custom::tools(),
            settings::tools(),
            skills::tools(),
            web::tools(),
            mcp::tools(),
            email::tools(),
            browser::tools(),
            schedules::tools(),
            webhooks::tools(),
            services::tools(),
            notify::tools(),
            shares::tools(),
            tangled::tools(),
            claude_code::tools(),
            tunnel::tools(),
            calendar::tools(),
            reminders::tools(),
            dictionary::tools(),
        ];
        let files = Files::new(pool.clone(), settings.clone(), &data);
        let programs = Programs::new(&data);
        let tangled = Tangled::new(programs.clone(), data.clone());
        let commands = Commands::new(pool, settings, data);
        Toolbox(Arc::new(Inner {
            tools: tools.into_iter().flatten().map(prepare).collect(),
            web: Web::default(),
            files,
            mcp: McpServers::new(vault.clone(), commands.clone()),
            vault,
            services_changed: Notify::new(),
            browsers: Browsers::new(commands.clone()),
            commands,
            programs,
            tangled,
        }))
    }

    pub fn commands(&self) -> &Commands {
        &self.0.commands
    }

    pub fn mcp(&self) -> &McpServers {
        &self.0.mcp
    }

    /// Whoever looks after services waits for this.
    pub fn services_changed(&self) -> &Notify {
        &self.0.services_changed
    }

    pub(crate) fn vault(&self) -> &Vault {
        &self.0.vault
    }

    pub fn programs(&self) -> &Programs {
        &self.0.programs
    }

    pub fn tangled(&self) -> &Tangled {
        &self.0.tangled
    }

    pub fn browsers(&self) -> &Browsers {
        &self.0.browsers
    }

    pub fn web(&self) -> &Web {
        &self.0.web
    }

    pub fn files(&self) -> &Files {
        &self.0.files
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.0.tools.iter().map(|(tool, ..)| tool.name).collect()
    }

    pub fn built_in(&self) -> impl Iterator<Item = ToolSpec> {
        self.0.tools.iter().map(|(_, spec, _)| spec.clone())
    }

    /// The tools to offer. Read again for every step, because the user or a
    /// tool may have changed them.
    pub async fn offer(&self, ctx: &ToolContext) -> Result<Offer, DbError> {
        let user_id = ctx.actor.user_id.expect("chats belong to users");
        let mut tx = begin(&ctx.pool, &ctx.actor).await?;
        let rules = store::policies(&mut tx, user_id, ctx.profile_id, ctx.chat_id).await?;
        let custom = store::custom_tools(&mut tx, user_id).await?;
        let loaded = match ctx.chat_id {
            Some(id) => secret_db::mcp::loaded_tools(&mut tx, id).await?,
            None => Vec::new(),
        };
        drop(tx);
        let secrets = secrets::visible(ctx).await?;
        let servers = mcp::visible(ctx).await?;
        let mail = email::is_used(ctx).await?;
        let browser = self.0.browsers.works(ctx).await;
        let denied = |name: &str| policy(&rules, name, Policy::Allow) == Policy::Deny;
        let listed = |name: &str| {
            let list = ctx.allowed.as_ref();
            list.is_none_or(|a| a.iter().any(|n| n == name))
        };
        let mut mcp: Vec<McpTool> = servers.iter().flat_map(mcp::known_tools).collect();
        mcp.retain(|t| !denied(&t.spec.name));
        let most = ctx.settings.system(keys::LISTED_TOOLS).await;
        let most = most.ok().and_then(|n| n.as_u64()).unwrap_or(30) as usize;
        let mut hidden = Vec::new();
        if mcp.len() > most {
            (mcp, hidden) = mcp.into_iter().partition(|t| loaded.contains(&t.spec.name));
        }
        // Whether a tool is of any use now.
        let fits = |name: &str| match name {
            mcp::SEARCH => !hidden.is_empty(),
            name if browser::NAMES.contains(&name) => browser,
            name if email::NAMES.contains(&name) => mail,
            name if tangled::NAMES.contains(&name) => self.0.programs.works(tangled::PROGRAM),
            name if tunnel::NAMES.contains(&name) => {
                tunnel::may_use(ctx) && self.0.programs.works(tunnel::PROGRAM)
            }
            name if calendar::NAMES.contains(&name) || reminders::NAMES.contains(&name) => {
                ctx.place == Place::Host && self.0.programs.works(eventkit::PROGRAM)
            }
            claude_code::NAME => {
                ctx.place == Place::Host && self.0.programs.works(claude_code::PROGRAM)
            }
            name => !mcp::FOR_SERVERS.contains(&name) || !servers.is_empty(),
        };
        let built_in = self.0.tools.iter().filter(|(tool, ..)| {
            (ctx.uses_memory || !tool.uses_memory)
                && (listed(tool.name) || tool.name == mcp::SEARCH)
                && !denied(tool.name)
                && fits(tool.name)
        });
        let mut specs: Vec<ToolSpec> = built_in.map(|(_, spec, _)| spec.clone()).collect();
        if let Some(search) = specs.iter_mut().find(|s| s.name == mcp::SEARCH) {
            let mut from: Vec<&str> = hidden.iter().map(|t| t.server.name.as_str()).collect();
            from.dedup();
            let more = format!(" {} are hidden, from: {}.", hidden.len(), from.join(", "));
            search.description.push_str(&more);
        }
        for spec in &mut specs {
            if secrets::USERS.contains(&spec.name.as_str()) {
                spec.description.push_str(&secrets::describe(&secrets));
            }
        }
        specs.extend(mcp.iter().map(|t| t.spec.clone()));
        // A profile with a list of tools gets only custom ones made for it.
        let custom = custom.into_iter().filter(|t| {
            t.enabled
                && custom::is_visible(t, ctx.profile_id)
                && (ctx.allowed.is_none() || t.profile_id.is_some())
                && !denied(&t.name)
        });
        let custom: Vec<CustomTool> = custom.collect();
        specs.extend(custom.iter().map(|t| ToolSpec {
            name: t.name.clone(),
            description: t.description.clone(),
            parameters: t.parameters.clone(),
        }));
        Ok(Offer {
            specs,
            custom: custom.into_iter().map(|t| (t.name.clone(), t)).collect(),
            mcp: mcp.into_iter().map(|t| (t.spec.name.clone(), t)).collect(),
            hidden,
            rules,
            secrets,
        })
    }

    /// Checks a call without doing anything. Problems are described so that
    /// the model can correct them.
    pub fn prepare<'a>(
        &'a self,
        ctx: &ToolContext,
        offer: &'a Offer,
        name: &str,
        arguments: &str,
    ) -> Result<Prepared<'a>, Outcome> {
        let prepared = self.try_prepare(ctx, offer, name, arguments);
        prepared.map_err(|error| outcome(name, Err(error)))
    }

    fn try_prepare<'a>(
        &'a self,
        ctx: &ToolContext,
        offer: &'a Offer,
        name: &str,
        arguments: &str,
    ) -> Result<Prepared<'a>, ToolError> {
        if name.is_empty() {
            let message =
                "This tool call is not valid JSON with a name and arguments. Write it again.";
            return Err(ToolError::Said(message.into()));
        }
        // Checked here too, because a model can ask for anything.
        if !offer.specs.iter().any(|spec| spec.name == name) {
            let names: Vec<&str> = offer.specs.iter().map(|t| t.name.as_str()).collect();
            let names = names.join(", ");
            return Err(ToolError::Said(format!(
                "There is no tool named {name}. Use one of: {names}"
            )));
        }
        let arguments = match arguments.trim() {
            "" => "{}",
            arguments => arguments,
        };
        let arguments: Value = serde_json::from_str(arguments)
            .map_err(|e| ToolError::Said(format!("The arguments are not valid JSON: {e}")))?;
        let built_in = self.0.tools.iter().find(|(tool, ..)| tool.name == name);
        let (kind, mut check) = match (built_in, offer.custom.get(name)) {
            (Some((tool, _, validator)), _) => {
                check_arguments(validator, &arguments)?;
                if name == ask::NAME {
                    ask::check(&arguments)?;
                }
                (Kind::BuiltIn(tool), (tool.check)(ctx, &arguments))
            }
            (None, _) if let Some(tool) = offer.mcp.get(name) => {
                // A server whose own description is broken decides for itself.
                if let Ok(validator) = custom::validator(&tool.spec.parameters) {
                    check_arguments(&validator, &arguments)?;
                }
                (Kind::Mcp(tool), tool.check())
            }
            (None, Some(tool)) => {
                check_arguments(&custom::validator(&tool.parameters)?, &arguments)?;
                let what = format!("Version {} of this custom tool", tool.version);
                (Kind::Custom(tool), run::check_code(ctx, &what))
            }
            (None, None) => unreachable!("every offered tool is one of these"),
        };
        let wanted = match &kind {
            Kind::BuiltIn(tool) if tool.runs_code => secrets::named(&arguments),
            Kind::Custom(tool) => tool.secrets.clone(),
            _ => Vec::new(),
        };
        secrets::check(&offer.secrets, &wanted, &mut check)?;
        let ask = check.always_ask || policy(&offer.rules, name, check.default) != Policy::Allow;
        Ok(Prepared {
            questions: (name == ask::NAME).then(|| arguments["questions"].clone()),
            kind,
            arguments,
            ask: ask.then_some(check.reason),
        })
    }

    /// `approved` says that the user has allowed exactly this call.
    pub async fn run(&self, ctx: &ToolContext, call: Prepared<'_>, approved: bool) -> Outcome {
        let ctx = ToolContext {
            confirmed: approved && call.ask.is_some(),
            ..ctx.clone()
        };
        let (name, result) = match call.kind {
            _ if call.ask.is_some() && !approved => {
                let message = "This needs the user's approval.";
                return outcome("", Err(ToolError::Said(message.into())));
            }
            Kind::BuiltIn(tool) => (tool.name, (tool.run)(&ctx, call.arguments).await),
            Kind::Mcp(tool) => {
                let result = self.0.mcp.call(&ctx, tool, call.arguments).await;
                (tool.spec.name.as_str(), result)
            }
            Kind::Custom(tool) => {
                let (code, secrets) = (&tool.code, &tool.secrets);
                let result =
                    run::run_custom(&ctx, &tool.name, code, secrets, &call.arguments).await;
                (tool.name.as_str(), result)
            }
        };
        (ctx.changed)();
        outcome(name, result)
    }

    /// Runs a custom tool because a person asked for exactly that.
    pub async fn test(&self, ctx: &ToolContext, tool: &CustomTool, arguments: &Value) -> Outcome {
        let checked = custom::validator(&tool.parameters);
        let result = match checked.and_then(|v| check_arguments(&v, arguments)) {
            Ok(()) => run::run_custom(ctx, &tool.name, &tool.code, &tool.secrets, arguments).await,
            Err(error) => Err(error),
        };
        (ctx.changed)();
        outcome(&tool.name, result)
    }

    /// A call from Python. Nobody is there to approve anything.
    async fn call_from_code(&self, ctx: &ToolContext, name: &str, arguments: &str) -> Outcome {
        let offer = match self.offer(ctx).await {
            Ok(offer) => offer,
            Err(error) => return outcome(name, Err(error.into())),
        };
        let call = match self.prepare(ctx, &offer, name, arguments) {
            Ok(call) => call,
            Err(outcome) => return outcome,
        };
        let runs_code = match &call.kind {
            Kind::BuiltIn(tool) => tool.runs_code,
            Kind::Custom(_) => true,
            Kind::Mcp(_) => false,
        };
        let refusal = match runs_code {
            false => call.ask.as_ref().map(|_| {
                "This needs the user's approval, so it cannot be used from code. Call the tool directly."
            }),
            true => Some("Tools that run code cannot be used from code."),
        };
        match refusal {
            Some(message) => outcome(name, Err(ToolError::Said(message.into()))),
            None => self.run(ctx, call, false).await,
        }
    }
}

fn shorten(text: String) -> String {
    match text.char_indices().nth(MAX_OUTPUT) {
        Some((end, _)) => format!("{}\n[cut here: the output was longer]", &text[..end]),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strictest_rule_wins_and_a_chat_cannot_lift_a_ban() {
        use Policy::*;
        let rule = |level: &str, policy: &str| ToolPolicy {
            profile_id: (level == "profile").then(Uuid::nil),
            chat_id: (level == "chat").then(Uuid::nil),
            tool: "t".into(),
            policy: policy.into(),
        };
        let cases: [(&[(&str, &str)], Policy); 8] = [
            (&[], Ask),
            (&[("user", "allow")], Allow),
            (&[("user", "allow"), ("profile", "ask")], Ask),
            (&[("user", "deny"), ("profile", "allow")], Deny),
            (&[("chat", "allow")], Allow),
            (&[("user", "ask"), ("chat", "allow")], Allow),
            (&[("profile", "deny"), ("chat", "allow")], Deny),
            (&[("user", "nonsense")], Deny),
        ];
        for (rules, expected) in cases {
            let rules: Vec<ToolPolicy> = rules.iter().map(|(l, p)| rule(l, p)).collect();
            assert_eq!(policy(&rules, "t", Ask), expected, "{rules:?}");
            assert_eq!(policy(&rules, "other", Ask), Ask);
        }
    }
}
