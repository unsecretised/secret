//! `secret settings`: system settings from the machine Secret runs on.

use anyhow::{Context as _, bail};
use clap::Subcommand;
use secret_db::settings::Target;
use secret_settings::{Applied, SettingsService};
use secret_types::{Actor, Scope};
use serde_json::Value;

#[derive(Subcommand)]
pub enum SettingsCommand {
    /// Show every system setting and its value
    List,
    /// Change a setting
    Set {
        name: String,
        /// Text, a number, true or false, or a JSON list
        value: String,
        /// Confirm a change that affects security
        #[arg(long)]
        yes: bool,
    },
    /// Return a setting to its default
    Reset {
        name: String,
        /// Confirm a change that affects security
        #[arg(long)]
        yes: bool,
    },
}

pub async fn run(command: SettingsCommand, settings: SettingsService) -> anyhow::Result<()> {
    let (name, value, yes) = match command {
        SettingsCommand::List => {
            for def in settings.registry().iter() {
                if def.scopes.contains(&Scope::System) {
                    println!("{:<28} {}", def.key, settings.system(def.key).await?);
                }
            }
            return Ok(());
        }
        SettingsCommand::Set { name, value, yes } => (name, Some(value), yes),
        SettingsCommand::Reset { name, yes } => (name, None, yes),
    };
    let def = settings
        .registry()
        .get(&name)
        .with_context(|| format!("there is no setting named {name}"))?;
    if def.needs_confirmation && !yes {
        bail!("{name} affects security; add --yes to change it");
    }
    // Text is tried first, so an ID made only of digits stays text.
    let value = value.map(|typed| {
        let text = Value::String(typed.clone());
        match def.kind.validate(&text) {
            Ok(()) => text,
            Err(_) => serde_json::from_str(&typed).unwrap_or(text),
        }
    });
    let Applied { needs_restart, .. } = settings
        .set(&Actor::CONSOLE, &Target::SYSTEM, &name, value, yes)
        .await?;
    println!("{name} is now {}.", settings.system(&name).await?);
    if needs_restart {
        println!("Restart Secret to apply it.");
    }
    Ok(())
}
