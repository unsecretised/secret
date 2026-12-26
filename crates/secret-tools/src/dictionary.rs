//! The words that speech gets wrong: how they are said, and what they are
//! misheard as.

use secret_db::dictionary::{self as store, Word};
use secret_db::{DbError, PgPool, audit, begin, lock};
use secret_types::Actor;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

/// Transcription is told of them, and does worse with a long list.
const MAX_WORDS: usize = 200;
const MAX_HEARD: usize = 10;
const MAX_LENGTH: usize = 100;

pub struct NewWord {
    pub word: String,
    pub say: Option<String>,
    pub heard: Vec<String>,
    pub by_agent: bool,
}

fn said<T>(text: impl Into<String>) -> Result<T, ToolError> {
    Err(ToolError::Said(text.into()))
}

fn tidy(name: &str, text: &str) -> Result<String, ToolError> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > MAX_LENGTH
        || text.chars().any(char::is_control)
        || !text.chars().any(char::is_alphanumeric)
    {
        return said(format!(
            "{name} must be 1 to {MAX_LENGTH} characters, with a letter or digit"
        ));
    }
    Ok(text)
}

/// Adds a word, or replaces what is known about it.
pub async fn save(pool: &PgPool, actor: &Actor, new: NewWord) -> Result<Word, ToolError> {
    let word = tidy("word", &new.word)?;
    let say = new.say.filter(|s| !s.trim().is_empty());
    let say = say.map(|s| tidy("say", &s)).transpose()?;
    if new.heard.len() > MAX_HEARD {
        return said(format!("heard must have at most {MAX_HEARD} entries"));
    }
    let mut heard: Vec<String> = Vec::new();
    for wrong in &new.heard {
        let wrong = tidy("heard", wrong)?;
        // One or two letters would be found everywhere.
        if wrong.chars().count() < 3 && wrong.is_ascii() {
            return said("what is in heard must have at least 3 characters");
        }
        if wrong != word && !heard.contains(&wrong) {
            heard.push(wrong);
        }
    }
    let user_id = actor.user_id.expect("words belong to users");
    let mut tx = begin(pool, actor).await?;
    lock(&mut tx, &format!("dictionary of {user_id}")).await?;
    let all = store::list(&mut tx, user_id).await?;
    let same = |other: &str| other.to_lowercase() == word.to_lowercase();
    if !all.iter().any(|w| same(&w.word)) && all.len() >= MAX_WORDS {
        return said("the dictionary is full; delete some words first");
    }
    // Two words cannot both be meant.
    let lower = |text: &String| text.to_lowercase();
    for other in all.iter().filter(|w| !same(&w.word)) {
        let clash = heard.iter().any(|h| lower(h) == lower(&other.word))
            || other.heard.iter().any(|h| lower(h) == lower(&word))
            || other
                .heard
                .iter()
                .any(|h| heard.iter().any(|n| lower(n) == lower(h)));
        if clash {
            return said(format!(
                "this conflicts with {:?} in the dictionary",
                other.word
            ));
        }
    }
    let author = if new.by_agent { "agent" } else { "user" };
    let saved = store::save(&mut tx, user_id, &word, say.as_deref(), &heard, author).await?;
    let detail = json!({ "author": author, "say": saved.say, "heard": saved.heard });
    audit::record(&mut tx, actor, "dictionary.save", &saved.word, detail).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(saved)
}

/// Whether there was such a word.
pub async fn delete(pool: &PgPool, actor: &Actor, word: &str) -> Result<bool, DbError> {
    let user_id = actor.user_id.expect("words belong to users");
    let mut tx = begin(pool, actor).await?;
    let found = store::delete(&mut tx, user_id, word.trim()).await?;
    if found {
        audit::record(&mut tx, actor, "dictionary.delete", word, json!({})).await?;
        tx.commit().await.map_err(DbError::from)?;
    }
    Ok(found)
}

/// How a word is said matters little, but what is misheard changes what the
/// user says from then on, and something the assistant read may be behind it.
fn check(ctx: &ToolContext, args: &Value) -> Check {
    let heard = args["heard"].as_array().into_iter().flatten();
    let heard: Vec<String> = heard.map(Value::to_string).collect();
    if heard.is_empty() {
        return Check::free(ctx, args);
    }
    Check {
        default: Policy::Ask,
        reason: format!(
            "Whenever you say something that is heard as {}, it will be written as {}.",
            heard.join(" or "),
            args["word"]
        ),
        ..Check::free(ctx, args)
    }
}

pub(crate) fn tools() -> Vec<Tool> {
    let word = json!({ "type": "string", "minLength": 1, "maxLength": MAX_LENGTH, "description": "As it is correctly written." });
    let tool = |name, description, properties, required, check, run| Tool {
        name,
        description,
        properties,
        required,
        uses_memory: false,
        runs_code: false,
        check,
        run,
    };
    vec![
        tool(
            "save_word",
            "Teach speech a word, such as a name or technical term: how to say it when answers are read aloud, and how to recognise it when the user speaks. Use it when the user corrects how you said or heard something. It replaces all that was saved about this word.",
            json!({
                "word": word,
                "say": { "type": "string", "maxLength": MAX_LENGTH, "description": "How it sounds, respelled in ordinary lowercase words or syllables that a reader would say right the first time, such as \"koober netties\" for Kubernetes. No phonetic symbols, and no capitals for stress. Leave out if it is said as it is written." },
                "heard": { "type": "array", "items": { "type": "string" }, "maxItems": MAX_HEARD, "description": "What was wrongly written when the user said it. It is replaced by the word from now on, so never list anything that the user could really mean. Needs approval. Leave out if unknown: saving the word already helps to recognise it." },
            }),
            &["word"],
            check,
            |ctx, args| Box::pin(add(ctx, args)),
        ),
        tool(
            "delete_word",
            "Remove a word from the speech dictionary.",
            json!({ "word": word }),
            &["word"],
            Check::free,
            |ctx, args| Box::pin(remove(ctx, args)),
        ),
        tool(
            "list_words",
            "List the speech dictionary: how words are said, and what they are misheard as.",
            json!({}),
            &[],
            Check::free,
            |ctx, args| Box::pin(list(ctx, args)),
        ),
    ]
}

#[derive(Deserialize)]
struct Given {
    word: String,
    say: Option<String>,
    #[serde(default)]
    heard: Vec<String>,
}

fn describe(w: &Word) -> String {
    let mut text = w.word.clone();
    if let Some(say) = &w.say {
        text.push_str(&format!(", said as {say:?}"));
    }
    if !w.heard.is_empty() {
        text.push_str(&format!(", misheard as {:?}", w.heard));
    }
    text
}

async fn add(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    let given: Given = arguments(args)?;
    let new = NewWord {
        word: given.word,
        say: given.say,
        heard: given.heard,
        by_agent: true,
    };
    let saved = save(&ctx.pool, &ctx.actor, new).await?;
    Ok(format!("Saved: {}.", describe(&saved)))
}

async fn remove(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    let given: Given = arguments(args)?;
    match delete(&ctx.pool, &ctx.actor, &given.word).await? {
        true => Ok("Deleted.".into()),
        false => said(format!("{} is not in the dictionary.", given.word)),
    }
}

async fn list(ctx: &ToolContext, _: Value) -> Result<String, ToolError> {
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let all = store::list(&mut tx, user_id).await?;
    if all.is_empty() {
        return Ok("The dictionary is empty.".into());
    }
    let lines: Vec<String> = all.iter().map(|w| format!("- {}", describe(w))).collect();
    Ok(lines.join("\n"))
}
