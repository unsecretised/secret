//! Sending the user a notification.

use secret_db::notifications::{self as store, New};
use secret_db::{DbError, begin};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{Check, Tool, ToolContext, ToolError, arguments};

const EVENT: &str = "assistant";
const PER_HOUR: i64 = 10;

pub(crate) fn tools() -> Vec<Tool> {
    vec![Tool {
        name: "notify",
        description: "Send a push notification to the user's devices. Only if they asked to be told, or if it cannot wait: they are told anyway when a chat finishes or waits for them.",
        properties: json!({
            "title": { "type": "string", "description": "A few words." },
            "message": { "type": "string", "description": "At most 250 characters are shown." },
        }),
        required: &["title", "message"],
        uses_memory: false,
        runs_code: false,
        check: Check::free,
        run: |ctx, args| Box::pin(notify(ctx, args)),
    }]
}

async fn notify(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        title: String,
        message: String,
    }
    let args: Args = arguments(args)?;
    let short = |text: &str, most: usize| -> String {
        let text = text.trim().chars().filter(|c| *c != '\0');
        text.take(most).collect()
    };
    let (title, message) = (short(&args.title, 100), short(&args.message, 500));
    if title.is_empty() || message.is_empty() {
        return Err(ToolError::Said(
            "title and message must not be empty.".into(),
        ));
    }
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    if store::last_hour(&mut tx, user_id, EVENT).await? >= PER_HOUR {
        let why =
            format!("There were {PER_HOUR} notifications in the last hour, which is the most.");
        return Err(ToolError::Said(why));
    }
    let new = New {
        user_id,
        key: &format!("assistant:{}", Uuid::now_v7()),
        event: EVENT,
        title: Some(&title),
        body: &message,
        chat_id: ctx.chat_id,
        run_id: None,
    };
    store::add(&mut tx, &new).await?;
    let devices = store::devices(&mut tx, user_id).await?.len();
    tx.commit().await.map_err(DbError::from)?;
    Ok(match devices {
        0 => "Saved, but the user has no device that gets notifications.".into(),
        _ => "It is being sent, unless the user has turned these off.".into(),
    })
}
