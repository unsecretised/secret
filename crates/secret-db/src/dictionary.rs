//! Words that speech gets wrong.

use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Word {
    pub id: Uuid,
    pub user_id: Uuid,
    pub word: String,
    /// Read aloud in its place.
    pub say: Option<String>,
    /// What transcription writes instead of it.
    pub heard: Vec<String>,
    /// `user` or `agent`.
    pub author: String,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

/// The last changed ones first.
pub async fn list(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Word>> {
    let query =
        sqlx::query_as("SELECT * FROM dictionary WHERE user_id = $1 ORDER BY updated_at DESC, id");
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

/// Adds a word, or replaces the same one, whatever its capitals.
pub async fn save(
    conn: &mut PgConnection,
    user_id: Uuid,
    word: &str,
    say: Option<&str>,
    heard: &[String],
    author: &str,
) -> Result<Word> {
    let query = sqlx::query_as(
        "INSERT INTO dictionary (id, user_id, word, say, heard, author)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (user_id, lower(word)) DO UPDATE SET word = excluded.word,
            say = excluded.say, heard = excluded.heard, author = excluded.author,
            updated_at = now()
         RETURNING *",
    );
    let query = query
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(word)
        .bind(say)
        .bind(heard)
        .bind(author);
    Ok(query.fetch_one(conn).await?)
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, word: &str) -> Result<bool> {
    let query =
        sqlx::query("DELETE FROM dictionary WHERE user_id = $1 AND lower(word) = lower($2)");
    let done = query.bind(user_id).bind(word).execute(conn).await?;
    Ok(done.rows_affected() > 0)
}
