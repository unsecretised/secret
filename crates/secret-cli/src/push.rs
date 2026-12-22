//! `secret push`: the key for Apple's push notifications.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use clap::Subcommand;
use secret_db::PgPool;
use secret_db::settings::Target;
use secret_settings::{SettingsService, keys};
use secret_types::Actor;
use secret_vault::Vault;
use serde_json::json;

#[derive(Subcommand)]
pub enum PushCommand {
    /// Show what is set up and what is missing
    Status,
    /// Store the key from Apple, encrypted, in place of any other
    ImportKey {
        /// The file from Apple, named like AuthKey_ABC123DEFG.p8
        file: PathBuf,
    },
    /// Remove the key, so that nothing is sent
    RemoveKey,
}

/// Apple puts the key's ID in the name of the file.
pub fn key_id(file: &Path) -> Option<&str> {
    let id = file.file_stem()?.to_str()?.strip_prefix("AuthKey_")?;
    let valid = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit();
    (id.len() == 10 && id.bytes().all(valid)).then_some(id)
}

pub async fn run(
    command: PushCommand,
    pool: &PgPool,
    settings: &SettingsService,
    vault: &Vault,
) -> anyhow::Result<()> {
    let actor = Actor::CONSOLE;
    match command {
        PushCommand::Status => {}
        PushCommand::ImportKey { file } => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("could not read {}", file.display()))?;
            secret_core::set_push_key(pool, vault, &actor, Some(&text)).await?;
            println!("The key is stored, encrypted. You can delete the file or keep it elsewhere.");
            if let Some(id) = key_id(&file) {
                let set = settings.set(
                    &actor,
                    &Target::SYSTEM,
                    keys::APNS_KEY_ID,
                    Some(json!(id)),
                    false,
                );
                set.await?;
                println!(
                    "{} is now {id}, from the name of the file.",
                    keys::APNS_KEY_ID
                );
            }
        }
        PushCommand::RemoveKey => {
            secret_core::set_push_key(pool, vault, &actor, None).await?;
            println!("The key is removed.");
        }
    }
    let status = secret_core::push_status(pool, settings).await?;
    match status.missing.as_slice() {
        [] => println!("Push notifications are set up."),
        missing => {
            println!(
                "Push notifications are off. Missing: {}.",
                missing.join(", ")
            );
            println!("Set the others with `secret settings set <name> <value>`.");
        }
    }
    Ok(())
}
