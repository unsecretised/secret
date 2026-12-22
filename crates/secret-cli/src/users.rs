//! `secret users`: managing accounts from the machine Secret runs on.

use clap::Subcommand;
use secret_auth::{AuthService, StatusChange};
use secret_settings::{SettingsService, keys};
use secret_types::{Actor, Role};

#[derive(Subcommand)]
pub enum UsersCommand {
    /// Show every account
    List,
    /// Let a pending or rejected user in
    Approve { handle: String },
    /// Turn a pending user away
    Reject { handle: String },
    /// Block a user and end their sessions
    Suspend { handle: String },
    /// Let a suspended user back in
    Reactivate { handle: String },
    /// Make someone an admin or a normal user
    Role {
        handle: String,
        #[arg(value_parser = ["admin", "user"])]
        role: String,
    },
    /// Delete a user and everything they own
    Delete {
        handle: String,
        /// Required, because this cannot be undone
        #[arg(long)]
        yes: bool,
    },
    /// Print a one-time code for someone who lost their passkeys
    Recover { handle: String },
}

pub async fn run(
    command: UsersCommand,
    auth: AuthService,
    settings: SettingsService,
) -> anyhow::Result<()> {
    let actor = &Actor::CONSOLE;
    let id = async |handle: &str| anyhow::Ok(auth.user_by_handle(actor, handle).await?.id);
    let (handle, change, done) = match command {
        UsersCommand::List => {
            let mut after = None;
            loop {
                let page = auth.users(actor, None, after, 100).await?;
                for user in &page {
                    println!(
                        "{:<32} {:<6} {:<10} {}",
                        user.handle,
                        user.role.as_str(),
                        user.status.as_str(),
                        user.display_name
                    );
                }
                after = page.last().map(|u| u.id);
                if page.len() < 100 {
                    return Ok(());
                }
            }
        }
        UsersCommand::Role { handle, role } => {
            let role = Role::parse(&role).expect("checked by clap");
            auth.set_role(actor, id(&handle).await?, role, true).await?;
            println!("{handle} now has the {} role.", role.as_str());
            return Ok(());
        }
        UsersCommand::Delete { handle, yes } => {
            let id = id(&handle).await?;
            if !yes {
                anyhow::bail!("this deletes {handle} and everything they own; add --yes to do it");
            }
            auth.delete_user(actor, id, true).await?;
            println!("Deleted {handle}.");
            return Ok(());
        }
        UsersCommand::Recover { handle } => {
            let code = auth.issue_recovery_code(&handle).await?;
            let url = settings.system(keys::PUBLIC_URL).await?;
            println!("Recovery code for {handle}: {code}");
            println!(
                "Use it once at {}/register, under \"Use a recovery code instead\".",
                url.as_str().unwrap_or("")
            );
            return Ok(());
        }
        UsersCommand::Approve { handle } => (handle, StatusChange::Approve, "Approved"),
        UsersCommand::Reject { handle } => (handle, StatusChange::Reject, "Rejected"),
        UsersCommand::Suspend { handle } => (handle, StatusChange::Suspend, "Suspended"),
        UsersCommand::Reactivate { handle } => (handle, StatusChange::Reactivate, "Reactivated"),
    };
    auth.change_status(actor, id(&handle).await?, change)
        .await?;
    println!("{done} {handle}.");
    Ok(())
}
