//! Values that code is given by name. The assistant never sees them: they go
//! from the vault into the environment of a command, and are hidden in what
//! it prints.

use std::collections::BTreeMap;

use secret_db::secrets::{self as store, Secret};
use secret_db::{DbError, PgPool, audit, begin, lock};
use secret_types::Actor;
use secret_vault::Vault;
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::commands::internal;
use crate::{Check, ToolContext, ToolError, Toolbox};

/// Tools that are told which there are.
pub(crate) const USERS: [&str; 3] = ["run_command", "run_python", "create_tool"];
const MAX_SECRETS: usize = 50;
/// For one command.
pub(crate) const MAX_USED: usize = 20;
/// Shorter ones would be hidden all over the output by chance.
const SHORTEST: usize = 8;

pub struct NewSecret {
    pub name: String,
    /// `None` keeps the one there is.
    pub value: Option<String>,
    pub description: String,
    pub allow: bool,
    pub profile_id: Option<Uuid>,
}

fn said(text: impl Into<String>) -> ToolError {
    ToolError::Said(text.into())
}

fn seal_name(id: Uuid) -> String {
    format!("secret:{id}")
}

/// Names are environment variables, but not those that decide how programs
/// run.
pub(crate) fn check_name(name: &str) -> Result<(), ToolError> {
    let valid = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_';
    if !name.starts_with(|c: char| c.is_ascii_uppercase())
        || name.len() > 64
        || !name.bytes().all(valid)
    {
        return Err(said(
            "a secret's name must be 1 to 64 capital letters, digits, and underscores, starting with a letter",
        ));
    }
    let reserved = [
        "PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "LANG", "PWD", "ENV", "BASH_ENV",
        "IFS", "PORT",
    ];
    let prefixes = ["SECRET_", "PYTHON", "LD_", "DYLD_"];
    if reserved.contains(&name) || prefixes.iter().any(|p| name.starts_with(p)) {
        return Err(said(format!(
            "{name} has a meaning of its own; choose another name"
        )));
    }
    Ok(())
}

/// Adds a secret, or replaces the one with this name. Only for people.
pub async fn save(
    pool: &PgPool,
    toolbox: &Toolbox,
    actor: &Actor,
    new: NewSecret,
) -> Result<Secret, ToolError> {
    check_name(&new.name)?;
    if new.description.chars().count() > 200 || new.description.contains(['\0', '\n']) {
        return Err(said(
            "description must be one line of at most 200 characters",
        ));
    }
    if let Some(value) = &new.value
        && (value.trim().len() < SHORTEST || value.len() > 10_000 || value.contains('\0'))
    {
        return Err(said("value must be 8 to 10,000 characters"));
    }
    let user_id = actor.user_id.expect("secrets belong to users");
    let mut tx = begin(pool, actor).await?;
    lock(&mut tx, &format!("secrets of {user_id}")).await?;
    let all = store::list(&mut tx, user_id).await?;
    let old = all.iter().find(|s| s.name == new.name);
    if old.is_none() && all.len() >= MAX_SECRETS {
        return Err(said("there are too many secrets; delete some first"));
    }
    let id = old.map_or_else(Uuid::now_v7, |s| s.id);
    let value = match (&new.value, old) {
        (Some(value), _) => toolbox.vault().seal(&seal_name(id), value),
        (None, Some(old)) => old.value.clone(),
        (None, None) => return Err(said("value is missing")),
    };
    let secret = Secret {
        id,
        user_id,
        profile_id: new.profile_id,
        name: new.name,
        description: new.description,
        value,
        allow: new.allow,
        created_at: OffsetDateTime::now_utc(),
        updated_at: OffsetDateTime::now_utc(),
    };
    let saved = store::save(&mut tx, &secret).await?;
    let detail = json!({ "allow": saved.allow, "new_value": new.value.is_some() });
    audit::record(&mut tx, actor, "secret.save", &saved.name, detail).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(saved)
}

/// Those that this chat may use.
pub(crate) async fn visible(ctx: &ToolContext) -> Result<Vec<Secret>, DbError> {
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let mut all = store::list(&mut tx, user_id).await?;
    all.retain(|s| s.profile_id.is_none() || s.profile_id == ctx.profile_id);
    Ok(all)
}

fn missing(name: &str) -> ToolError {
    said(format!(
        "There is no secret named {name}. Ask the user to add it to their secrets, not to write it in the chat."
    ))
}

/// The values of those with these names.
pub(crate) async fn open(
    ctx: &ToolContext,
    names: &[String],
) -> Result<BTreeMap<String, String>, ToolError> {
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let all = visible(ctx).await?;
    let vault: &Vault = ctx.tools.vault();
    let open = |name: &String| {
        let found = all.iter().find(|s| s.name == *name);
        let secret = found.ok_or_else(|| missing(name))?;
        let value = vault.unseal(&seal_name(secret.id), &secret.value);
        Ok((name.clone(), value.map_err(internal)?.to_string()))
    };
    names.iter().map(open).collect()
}

/// The argument that asks for them.
pub(crate) fn property() -> Value {
    json!({
        "type": "array", "items": { "type": "string" }, "maxItems": MAX_USED,
        "description": "Names of the user's secrets that it needs, and no others. Each is set as the environment variable of that name. You cannot see the values; never print them or write them to files.",
    })
}

pub(crate) fn named(arguments: &Value) -> Vec<String> {
    let names = arguments["secrets"].as_array().into_iter().flatten();
    names.filter_map(Value::as_str).map(Into::into).collect()
}

/// For the description of a tool.
pub(crate) fn describe(all: &[Secret]) -> String {
    if all.is_empty() {
        return String::new();
    }
    let one = |s: &Secret| match s.description.as_str() {
        "" => s.name.clone(),
        about => format!("{} ({about})", s.name),
    };
    let all: Vec<String> = all.iter().map(one).collect();
    format!(" The user's secrets are: {}.", all.join(", "))
}

/// Whoever is asked is told of them, and is asked whatever the rules for the
/// tool say, unless the user has allowed all of these secrets.
pub(crate) fn check(all: &[Secret], wanted: &[String], check: &mut Check) -> Result<(), ToolError> {
    if wanted.is_empty() {
        return Ok(());
    }
    for name in wanted {
        let found = all.iter().find(|s| s.name == *name);
        check.always_ask |= !found.ok_or_else(|| missing(name))?.allow;
    }
    let names = wanted.join(", ");
    check
        .reason
        .push_str(&format!(" It can read these secrets of yours: {names}."));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_change_how_programs_run() {
        for good in ["GITHUB_TOKEN", "A", "KEY2"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "token",
            "2KEY",
            "A-B",
            "PATH",
            "SECRET_CALLS",
            "DYLD_INSERT_LIBRARIES",
            "PYTHONPATH",
        ] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }
}
