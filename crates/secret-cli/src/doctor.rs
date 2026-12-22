use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use secret_core::Programs;
use secret_exec::Sandboxes;
use secret_settings::{Registry, SettingsService, keys};

use crate::database::Database;

/// Programs of others that some features need.
const TOOLS: [(&str, &str); 4] = [
    ("cloudflared", "Cloudflare Tunnel"),
    ("github-mcp-server", "GitHub"),
    ("tangled", "Tangled"),
    ("claude", "Claude Code"),
];

pub async fn run(database: &Database) -> ExitCode {
    let mut healthy = true;
    let mut required = |ok: bool, label: &str, detail: String| {
        println!(
            "{} {label}: {detail}",
            if ok { "ok     " } else { "FAILED " }
        );
        healthy &= ok;
    };

    println!("Required");
    match secret_db::connect(&database.app_url).await {
        Err(error) => required(false, "Postgres", format!("{error}. Run `secret onboard`.")),
        Ok(db) => {
            match secret_db::server_info(&db).await {
                Err(error) => required(false, "Postgres", error.to_string()),
                Ok(info) => {
                    required(true, "Postgres", info.version);
                    let detail = if info.bypasses_rls {
                        "ignores row-level security; use secret_app"
                    } else {
                        "row-level security applies"
                    };
                    required(
                        !info.bypasses_rls,
                        &format!("role {}", info.role),
                        detail.into(),
                    );
                    let detail = if info.pgvector_available {
                        "available"
                    } else {
                        "missing; run `brew install pgvector`"
                    };
                    required(info.pgvector_available, "pgvector", detail.into());
                }
            }
            match secret_db::pending_migrations(&db).await {
                Err(error) => required(false, "migrations", error.to_string()),
                Ok(0) => required(true, "migrations", "up to date".into()),
                Ok(n) => required(
                    false,
                    "migrations",
                    format!("{n} pending; run `secret migrate`"),
                ),
            }
            let in_use = secret_models::vault_in_use(&db).await.unwrap_or(false);
            match database.key_source().exists() {
                Err(error) => required(false, "master key", error.to_string()),
                Ok(true) => required(true, "master key", "present".into()),
                Ok(false) if in_use => required(
                    false,
                    "master key",
                    "missing, so stored API keys and other secrets cannot be read".into(),
                ),
                Ok(false) => required(true, "master key", "will be made when first needed".into()),
            }
        }
    }

    println!("\nRunning code");
    match sandbox(database).await {
        Ok(image) => println!("ok      sandbox: {image}"),
        Err(error) => {
            println!("not set up, so only people who may use this Mac can run code: {error}")
        }
    }
    match std::path::Path::new("/usr/bin/python3").exists() {
        true => println!("ok      python3"),
        false => println!(
            "missing /usr/bin/python3: install Apple's command line tools with `xcode-select --install`"
        ),
    }
    if cfg!(target_os = "macos") {
        match crate::mac::of_service(false) {
            Ok(access) => println!("        {access} Run `secret mac-access --ask` to be asked."),
            Err(error) => println!("        Calendar and Reminders: could not check: {error:#}"),
        }
    }

    println!("\nOptional");
    match extras(database).await {
        Ok(all) => {
            for Extra {
                name,
                path,
                problem,
            } in all
            {
                match (problem, path) {
                    (Some(why), _) => println!("off     {name}: {why}"),
                    (None, Some(path)) => println!("ok      {name}: {}", path.display()),
                    (None, None) => println!("ok      {name}"),
                }
            }
        }
        Err(error) => println!("could not be checked: {error:#}"),
    }
    if healthy {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Something that Secret works without.
pub struct Extra {
    pub name: &'static str,
    /// Where its program is.
    path: Option<PathBuf>,
    /// Why it is off.
    pub problem: Option<String>,
}

pub async fn extras(database: &Database) -> anyhow::Result<Vec<Extra>> {
    let db = secret_db::connect(&database.app_url).await?;
    let settings = SettingsService::new(db.clone(), Arc::new(Registry::builtin()));
    let programs = Programs::new(&database.data_folder()?);
    secret_core::check_programs(&programs, &settings).await;
    let mut all: Vec<Extra> = TOOLS
        .iter()
        .map(|(tool, name)| {
            let path = programs.find(tool);
            let missing = path.is_none().then(|| format!("{tool} is not installed"));
            Extra {
                name,
                path,
                problem: programs.why_off(tool).or(missing),
            }
        })
        .collect();
    let backups = crate::backup::problem(database, &db, &settings).await;
    all.push(Extra {
        name: "Backups",
        path: None,
        problem: backups.unwrap_or_else(|e| Some(format!("{e:#}"))),
    });
    let missing = secret_core::push_status(&db, &settings).await?.missing;
    all.push(Extra {
        name: "Push notifications",
        path: None,
        problem: (!missing.is_empty()).then(|| format!("{} not set", missing.join(", "))),
    });
    Ok(all)
}

/// The sandbox image, if sandboxes can be used.
async fn sandbox(database: &Database) -> anyhow::Result<String> {
    let db = secret_db::connect(&database.app_url).await?;
    let settings = SettingsService::new(db, Arc::new(Registry::builtin()));
    let image = settings.system(keys::SANDBOX_IMAGE).await?;
    let image = image.as_str().unwrap_or_default().to_owned();
    Sandboxes::check(&image).await?;
    Ok(image)
}
