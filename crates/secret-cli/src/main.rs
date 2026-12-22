mod backup;
mod database;
mod doctor;
mod mac;
mod onboard;
mod push;
mod serve;
mod service;
mod settings;
mod update;
mod users;

use std::process::ExitCode;
use std::sync::Arc;

use anyhow::Context as _;
use clap::{Parser, Subcommand};
use secret_auth::{AuthService, SetupCode};
use secret_exec::Sandboxes;
use secret_settings::{Registry, SettingsService, keys};

use database::{DEFAULT_ADMIN_URL, Database, DatabaseArgs};

#[derive(Parser)]
#[command(name = "secret", version, about = "A self-hosted AI agent harness")]
struct Cli {
    #[command(flatten)]
    database: DatabaseArgs,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Set up Secret step by step. Safe to stop and run again
    Onboard,
    /// Run the server
    Serve(serve::ServeArgs),
    /// Check whether a running server is ready
    Status {
        #[arg(long)]
        url: Option<String>,
    },
    /// Check that this machine has what Secret needs
    Doctor,
    /// Follow the background service's log
    Logs,
    /// Save everything in one encrypted file
    Backup(backup::BackupArgs),
    /// Bring back what is in a backup
    Restore(backup::RestoreArgs),
    /// Manage accounts
    #[command(subcommand)]
    Users(users::UsersCommand),
    /// See and change system settings
    #[command(subcommand)]
    Settings(settings::SettingsCommand),
    /// Run Secret in the background, starting when you log in
    #[command(subcommand)]
    Service(ServiceCommand),
    /// Look after the sandboxes that code runs in
    #[command(subcommand)]
    Sandbox(SandboxCommand),
    /// Set up push notifications for Apple devices
    #[command(subcommand)]
    Push(push::PushCommand),
    /// See whether the assistant may use Calendar and Reminders on this Mac
    MacAccess {
        /// Have macOS ask you, if it has not yet
        #[arg(long)]
        ask: bool,
        /// For this terminal instead of the background service
        #[arg(long, hide = true)]
        direct: bool,
    },
    /// Print a new code for creating the admin account
    SetupCode,
    /// Create Secret's Postgres roles and database, then apply migrations
    InitDb {
        /// Postgres URL of a role that may create roles and databases
        #[arg(long, default_value = DEFAULT_ADMIN_URL)]
        admin_url: String,
    },
    /// Apply pending database migrations
    Migrate {
        /// Only say how many there are
        #[arg(long)]
        pending: bool,
    },
    /// Replace this program with another version, and go back if that fails
    Update(update::UpdateArgs),
    /// Handle one document for the server, which stays safe if this crashes
    #[command(hide = true)]
    Document,
    /// Print docs/settings.md
    #[command(hide = true)]
    SettingsDocs,
}

#[derive(Subcommand)]
enum SandboxCommand {
    /// Start Apple's container service and download the sandbox image
    Setup,
}

#[derive(Subcommand)]
enum ServiceCommand {
    /// Install and start the service, replacing an earlier one
    Install,
    /// Stop and remove the service. Keeps all data
    Uninstall,
    /// Stop it until you log in again or start it
    Stop,
    /// Start it, again if it runs
    Start,
}

#[tokio::main]
async fn main() -> ExitCode {
    // Rust ignores the signal for a closed pipe, and `println` then panics.
    // Whoever reads the output, like `head`, just has had enough.
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let text = info.payload_as_str().unwrap_or_default();
        if text.starts_with("failed printing to stdout") && text.contains("Broken pipe") {
            std::process::exit(141);
        }
        usual(info);
    }));
    let cli = Cli::parse();
    match run(cli).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    if let Command::Document = cli.command {
        // Knows nothing of the database, and is told nothing.
        secret_files::documents::worker::serve()?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut db = Database::resolve(cli.database)?;
    match cli.command {
        Command::Onboard => onboard::run(db).await?,
        Command::Serve(args) => serve::run(args, &db).await?,
        Command::Status { url } => {
            let url = match url {
                Some(url) => url,
                None => update::address(&services(&db).await?.1).await?,
            };
            return status(&url).await;
        }
        Command::Doctor => return Ok(doctor::run(&db).await),
        Command::Logs => {
            let path = service::manager()?.log_file();
            let tail = std::process::Command::new("tail")
                .args(["-n", "200", "-F"])
                .arg(path)
                .status()?;
            return Ok(if tail.success() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Command::Users(command) => {
            let (auth, settings) = services(&db).await?;
            users::run(command, auth, settings).await?;
        }
        Command::Settings(command) => {
            let (_, settings) = services(&db).await?;
            settings::run(command, settings).await?;
        }
        Command::Service(ServiceCommand::Install) => {
            // Fail here, where it can be seen, not in the service's log.
            services(&db).await?;
            service::manager()?.install(&db)?;
            println!("Installed. Check it with `secret status`.");
        }
        Command::Backup(args) => {
            let (_, settings) = services(&db).await?;
            let pool = secret_db::connect(&db.app_url).await?;
            backup::run(args, &db, &pool, &settings).await?;
        }
        Command::Restore(args) => backup::restore(args, &db).await?,
        Command::Service(ServiceCommand::Stop) => {
            service::manager()?.stop()?;
            println!("Stopped.");
        }
        Command::Service(ServiceCommand::Start) => {
            service::manager()?.start()?;
            println!("Started. Check it with `secret status`.");
        }
        Command::Service(ServiceCommand::Uninstall) => {
            service::manager()?.uninstall()?;
            println!("Removed. Your data is unchanged.");
        }
        Command::Sandbox(SandboxCommand::Setup) => {
            let (_, settings) = services(&db).await?;
            let image = settings.system(keys::SANDBOX_IMAGE).await?;
            let image = image.as_str().unwrap_or_default();
            println!(
                "Preparing {image}. The first time, this downloads about a gigabyte and takes a minute or more."
            );
            Sandboxes::set_up(image).await?;
            Sandboxes::check(image).await?;
            println!("The sandbox is ready.");
        }
        Command::Push(command) => {
            let (_, settings) = services(&db).await?;
            let pool = secret_db::connect(&db.app_url).await?;
            let vault = secret_models::open_vault(&pool, &db.key_source())
                .await
                .context("could not open the store of encrypted credentials")?;
            push::run(command, &pool, &settings, &vault).await?;
        }
        Command::MacAccess { ask, direct } => {
            if direct {
                println!("{}", serde_json::to_string(&mac::direct(ask)?)?);
            } else {
                if ask {
                    println!("Answer the questions macOS shows.");
                }
                println!("{}", mac::of_service(ask)?);
            }
        }
        Command::SetupCode => {
            let (auth, settings) = services(&db).await?;
            match auth.new_setup_code().await? {
                SetupCode::New(code) => {
                    let url = settings.system(keys::PUBLIC_URL).await?;
                    println!("{}/register#code={code}", url.as_str().unwrap_or(""));
                    println!("Works once, for 24 hours. The first account becomes the admin.");
                }
                SetupCode::NotNeeded => println!("The admin account already exists."),
            }
        }
        Command::InitDb { admin_url } => {
            db.prepare(&admin_url).await?;
            println!("Database {} is ready.", db.name()?);
        }
        Command::Update(args) => update::run(args, &db, service::manager()?.as_ref()).await?,
        Command::Migrate { pending: true } => {
            let pool = secret_db::connect(&db.app_url).await?;
            println!("{}", secret_db::pending_migrations(&pool).await?);
        }
        Command::Migrate { pending: false } => {
            db.migrate().await?;
            println!("Database is up to date.");
        }
        Command::Document => unreachable!("handled above"),
        Command::SettingsDocs => print!("{}", Registry::builtin().to_markdown()),
    }
    Ok(ExitCode::SUCCESS)
}

/// For commands that act on the database directly, without a running server.
async fn services(db: &Database) -> anyhow::Result<(AuthService, SettingsService)> {
    let pool = secret_db::connect(&db.app_url)
        .await
        .context("could not connect to Postgres; try `secret doctor`")?;
    if secret_db::pending_migrations(&pool).await? > 0 {
        anyhow::bail!("the database needs an update; run `secret migrate`");
    }
    let settings = SettingsService::new(pool.clone(), Arc::new(Registry::builtin()));
    Ok((AuthService::new(pool, settings.clone()), settings))
}

async fn status(url: &str) -> anyhow::Result<ExitCode> {
    let endpoint = format!("{}/health/ready", url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()?;
    Ok(match client.get(&endpoint).send().await {
        Ok(response) if response.status().is_success() => {
            println!("Secret is ready at {url}");
            ExitCode::SUCCESS
        }
        Ok(response) => {
            println!(
                "Secret is running at {url} but not ready ({})",
                response.status()
            );
            ExitCode::FAILURE
        }
        Err(_) => {
            println!("Nothing is answering at {url}");
            ExitCode::FAILURE
        }
    })
}
