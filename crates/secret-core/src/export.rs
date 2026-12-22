//! Taking a chat elsewhere.

use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;

use crate::chats::ChatDetail;
use crate::parts;

impl ChatDetail {
    /// Every branch, with nothing left out.
    pub fn to_json(&self) -> Value {
        let when = |t: time::OffsetDateTime| t.format(&Rfc3339).expect("a date in this era");
        let chat = self.chat();
        let messages = self.all_messages().iter();
        json!({
            "format": "secret.chat.v1",
            "title": chat.title,
            "created_at": when(chat.created_at),
            "head_message_id": chat.head_message_id,
            "messages": messages.map(|m| json!({
                "id": m.id, "parent_id": m.parent_id, "role": m.role, "status": m.status,
                "parts": m.parts, "error": m.error, "model": m.model, "endpoint": m.endpoint,
                "prompt_tokens": m.prompt_tokens, "completion_tokens": m.completion_tokens,
                "first_output_ms": m.first_output_ms, "duration_ms": m.duration_ms, "output_ms": m.output_ms,
                "created_at": when(m.created_at),
            })).collect::<Vec<_>>(),
        })
    }

    /// The visible branch, for reading. Without thinking.
    pub fn to_markdown(&self) -> String {
        let mut text = format!("# {}\n", self.chat().title);
        for m in self.visible() {
            let notices = parts::notices(&parts::parse(&m.parts));
            if !notices.is_empty() {
                text.push_str(&format!("\n## Secret\n\n{notices}\n"));
                continue;
            }
            let speaker = match (m.role.as_str(), &m.model) {
                ("user", _) => "You".to_owned(),
                (_, Some(model)) => format!("Assistant ({model})"),
                _ => "Assistant".to_owned(),
            };
            text.push_str(&format!("\n## {speaker}\n\n{}\n", m.body.trim()));
            if m.status != "complete" {
                text.push_str(&format!("\n*({})*\n", m.status));
            }
        }
        text
    }
}
