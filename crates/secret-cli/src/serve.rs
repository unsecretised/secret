use std::io::IsTerminal;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, bail};
use clap::Args;
use secret_api::{AppState, AuthMode};
use secret_auth::AuthService;
use secret_core::Engine;
use secret_files::documents::worker;
use secret_models::ModelService;
use secret_scheduler::SystemLoad;
use secret_settings::{Context, Registry, SettingsService, keys};
use secret_types::Actor;
use serde_json::Value;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::broadcast::error::RecvError;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry as Subscriber, fmt, reload};

use crate::backup;
use crate::database::Database;

#[derive(Args)]
pub struct ServeArgs {
    /// Skip sign-in and act as a development admin. Loopback addresses only.
    #[arg(long)]
    dev: bool,
    /// Override the server.port setting. 0 picks a free port.
    #[arg(long)]
    port: Option<u16>,
}

type LogHandle = reload::Handle<EnvFilter, Subscriber>;

pub async fn run(args: ServeArgs, database: &Database) -> anyhow::Result<()> {
    let log = init_logging();
    if backup::half_restored(database)? {
        bail!("a restore was cut off; put everything back with `secret restore --undo`");
    }
    let db = secret_db::connect(&database.app_url)
        .await
        .context("could not connect to Postgres; try `secret doctor`")?;
    let info = secret_db::server_info(&db).await?;
    if info.bypasses_rls {
        bail!(
            "Postgres role {} ignores row-level security, which keeps users' data apart. Use secret_app.",
            info.role
        );
    }
    let pending = secret_db::pending_migrations(&db).await?;
    if pending > 0 {
        bail!("{pending} database migration(s) pending; run `secret migrate`");
    }

    if secret_db::unknown_migrations(&db).await? > 0 {
        bail!("the database is from a newer Secret; update this one");
    }

    let claim = claim(&database.app_url).await?;

    let settings = SettingsService::new(db.clone(), Arc::new(Registry::builtin()));
    // Subscribe before the first read, so no change is missed in between.
    let changes = settings.subscribe();
    apply_log_level(&settings, &log).await?;

    let ip: IpAddr = system_setting(&settings, keys::BIND_ADDRESS)
        .await?
        .as_str()
        .context("not a string")?
        .parse()?;
    let port = match args.port {
        Some(port) => port,
        None => u16::try_from(
            system_setting(&settings, keys::PORT)
                .await?
                .as_u64()
                .context("not a number")?,
        )?,
    };
    let mode = if args.dev {
        if !ip.is_loopback() {
            bail!("--dev has no sign-in, so it refuses to listen on {ip}");
        }
        AuthMode::Development {
            user_id: secret_db::users::ensure_development_user(&db).await?,
        }
    } else {
        AuthMode::Normal
    };

    allow_more_files();
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(ip, port))
        .await
        .with_context(|| format!("could not listen on {ip} port {port}"))?;
    println!("Secret is listening on http://{}", listener.local_addr()?);
    if args.dev {
        println!("Development mode: anyone on this machine has admin access.");
    }
    let auth = AuthService::new(db.clone(), settings.clone());
    if auth.needs_setup().await? {
        println!("No one has signed up yet. Run `secret onboard` to create the admin account.");
    }
    let vault = secret_models::open_vault(&db, &database.key_source())
        .await
        .context("could not open the store of encrypted credentials")?;
    let models = ModelService::new(db.clone(), settings.clone(), vault);
    let load = Arc::new(SystemLoad::default());
    worker::use_program(std::env::current_exe().context("could not find this program")?);
    let engine = Engine::new(
        db.clone(),
        settings.clone(),
        models,
        load,
        database.data_folder()?,
    );
    engine.start().await?;
    tokio::spawn(upkeep(auth.clone(), engine.clone()));
    tokio::spawn(backup::keep_making(
        database.clone(),
        db.clone(),
        settings.clone(),
        engine.clone(),
    ));

    tokio::spawn(follow_log_level(settings.clone(), changes, log));
    let mut terminate = signal(SignalKind::terminate())?;
    let (tell, mut replaced) = tokio::sync::oneshot::channel();
    tokio::spawn(keep_claim(database.app_url.clone(), claim, tell));
    let is_replaced = Arc::new(AtomicBool::new(false));
    let was_replaced = is_replaced.clone();
    let app = secret_api::router(AppState::new(
        db.clone(),
        settings,
        auth,
        engine.clone(),
        mode,
    ));
    secret_api::serve(listener, app, async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
            _ = &mut replaced => is_replaced.store(true, Ordering::SeqCst),
        }
        tracing::info!("shutting down");
        // Before waiting for open connections, since followers of an answer
        // stay connected until it ends.
        engine.shut_down().await;
    })
    .await;
    db.close().await;
    if was_replaced.load(Ordering::SeqCst) {
        bail!("another Secret server has taken over this database while it could not be reached");
    }
    Ok(())
}

/// The claim ends with its connection, so it is made again when Postgres comes
/// back. If another server was faster, `tell` hears of it.
async fn keep_claim(
    url: String,
    mut claim: secret_db::PgConnection,
    tell: tokio::sync::oneshot::Sender<()>,
) {
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if secret_db::is_alive(&mut claim).await {
            continue;
        }
        tracing::warn!("lost the connection to Postgres");
        let mut taken = 0;
        claim = loop {
            match secret_db::claim_server(&url).await {
                Ok(Some(claim)) => break claim,
                // Postgres may not have noticed yet that the old one is gone.
                Ok(None) if taken < 30 => taken += 1,
                Ok(None) => {
                    let _ = tell.send(());
                    return;
                }
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        };
        tracing::info!("Postgres can be reached again");
    }
}

/// macOS gives background services only 256 open files, which a hundred
/// people reading along would use up.
fn allow_more_files() {
    use rustix::process::{Resource, getrlimit, setrlimit};
    const WANTED: u64 = 10240;
    let mut limit = getrlimit(Resource::Nofile);
    if limit.current.is_some_and(|now| now < WANTED) {
        limit.current = Some(limit.maximum.map_or(WANTED, |most| most.min(WANTED)));
        if let Err(error) = setrlimit(Resource::Nofile, limit) {
            tracing::warn!(%error, "could not allow more open files");
        }
    }
}

/// Makes sure no other server uses this database. Waits a little, because a
/// server that is being replaced may still be finishing.
async fn claim(url: &str) -> anyhow::Result<secret_db::PgConnection> {
    for _ in 0..30 {
        if let Some(claim) = secret_db::claim_server(url).await? {
            return Ok(claim);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!(
        "another Secret server is using this database, perhaps the background service; stop it first"
    );
}

/// Hourly housekeeping.
async fn upkeep(auth: AuthService, engine: Engine) {
    let mut hourly = tokio::time::interval(Duration::from_secs(3600));
    loop {
        hourly.tick().await;
        // Says in the log which of them cannot be used, and why.
        engine.check_programs().await;
        if let Err(error) = auth.delete_expired_sessions().await {
            tracing::error!(%error, "could not delete expired sessions");
        }
        if let Err(error) = engine.clean_up().await {
            tracing::error!(%error, "could not delete old events");
        }
    }
}

fn init_logging() -> LogHandle {
    let (filter, handle) = reload::Layer::new(EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filter)
        .with(
            fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(std::io::stderr().is_terminal()),
        )
        .init();
    handle
}

async fn system_setting(settings: &SettingsService, key: &str) -> anyhow::Result<Value> {
    let effective = settings
        .get(&Actor::SERVER, &Context::default(), key)
        .await
        .with_context(|| format!("could not read {key}"))?;
    Ok(effective.value)
}

async fn apply_log_level(settings: &SettingsService, log: &LogHandle) -> anyhow::Result<()> {
    let level = system_setting(settings, keys::LOG_LEVEL).await?;
    let level = level.as_str().context("not a string")?;
    // Dependencies stay at info or quieter: their debug output can include
    // query parameters and headers.
    let filter = match level {
        "debug" | "trace" => format!(
            "info,secret_api={level},secret_auth={level},secret_cli={level},secret_core={level},secret_db={level},secret_exec={level},secret_memory={level},secret_models={level},secret_scheduler={level},secret_settings={level},secret_tools={level},tower_http={level}"
        ),
        quieter => quieter.to_owned(),
    };
    let filter = EnvFilter::try_new(filter)?;
    let current = log.with_current(ToString::to_string)?;
    if current != filter.to_string() {
        log.reload(filter)?;
    }
    Ok(())
}

async fn follow_log_level(
    settings: SettingsService,
    mut changes: tokio::sync::broadcast::Receiver<secret_settings::Changed>,
    log: LogHandle,
) {
    loop {
        // Changes made by `secret settings` happen in another process and are
        // not announced here, so also look now and then.
        match tokio::time::timeout(Duration::from_secs(5), changes.recv()).await {
            Ok(Ok(change)) if change.key != keys::LOG_LEVEL => continue,
            Ok(Err(RecvError::Closed)) => return,
            _ => {}
        }
        if let Err(error) = apply_log_level(&settings, &log).await {
            tracing::error!(%error, "could not apply the log level");
        }
    }
}
