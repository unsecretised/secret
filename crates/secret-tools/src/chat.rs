//! Tools for the chat itself.

use secret_db::{DbError, begin, chats};
use serde::Deserialize;
use serde_json::json;

use crate::{Check, Tool, ToolError, arguments};

pub fn tools() -> Vec<Tool> {
    vec![Tool {
        name: "rename_chat",
        description: "Rename this chat. Only when the user asks for it.",
        properties: json!({ "title": { "type": "string", "minLength": 1, "maxLength": 200 } }),
        required: &["title"],
        uses_memory: false,
        runs_code: false,
        check: Check::free,
        run: |ctx, args| {
            Box::pin(async move {
                #[derive(Deserialize)]
                struct Args {
                    title: String,
                }
                let title = arguments::<Args>(args)?.title;
                let title: String = title.trim().chars().filter(|c| !c.is_control()).collect();
                if title.is_empty() {
                    return Err(ToolError::Said("The title is empty.".into()));
                }
                let Some(chat_id) = ctx.chat_id else {
                    return Err(ToolError::Said("There is no chat here.".into()));
                };
                let user_id = ctx.actor.user_id.expect("chats belong to users");
                let mut tx = begin(&ctx.pool, &ctx.actor).await?;
                chats::rename(&mut tx, user_id, chat_id, &title).await?;
                tx.commit().await.map_err(DbError::from)?;
                Ok(format!("Renamed to: {title}"))
            })
        },
    }]
}
