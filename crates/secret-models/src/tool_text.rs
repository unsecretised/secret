//! Tool calls written as text, for models or servers without native support.
//! The format is the one many open models were trained on.

use serde_json::{Value, json};

use crate::client::{ChatMessage, ToolSpec};

const OPEN: &str = "<tool_call>";
const CLOSE: &str = "</tool_call>";
pub const OUTPUT_OPEN: &str = "<tool_response>";
const OUTPUT_CLOSE: &str = "</tool_response>";

/// The conversation with tools, calls, and outputs written out.
pub fn messages(messages: &[ChatMessage], tools: &[ToolSpec]) -> Value {
    let mut out: Vec<(&str, String)> = Vec::new();
    if !tools.is_empty() {
        let mut text = format!(
            "You can use tools. To use one, reply with exactly this, and nothing after it:\n\
             {OPEN}\n{{\"name\": \"<tool>\", \"arguments\": {{...}}}}\n{CLOSE}\n\
             The result comes back inside {OUTPUT_OPEN}. Only use a tool if it helps. Tools:\n"
        );
        for t in tools {
            let line =
                json!({ "name": t.name, "description": t.description, "parameters": t.parameters });
            text.push_str(&format!("{line}\n"));
        }
        out.push(("system", text));
    }
    for m in messages {
        let mut content = m.content.clone();
        for call in &m.tool_calls {
            let arguments = serde_json::from_str(&call.arguments).unwrap_or(json!(call.arguments));
            let call = json!({ "name": call.name, "arguments": arguments });
            content.push_str(&format!("\n{OPEN}\n{call}\n{CLOSE}"));
        }
        let role = match m.role {
            "tool" => {
                content = format!("{OUTPUT_OPEN}\n{content}\n{OUTPUT_CLOSE}");
                "user"
            }
            role => role,
        };
        match out.last_mut() {
            // Many models insist that roles alternate.
            Some((last, text)) if *last == role => {
                // The rest of the system prompt comes first.
                *text = match role {
                    "system" => format!("{}\n\n{text}", content.trim()),
                    _ => format!("{text}\n\n{}", content.trim()),
                };
            }
            _ => out.push((role, content.trim().to_owned())),
        }
    }
    let out = out
        .iter()
        .map(|(role, content)| json!({ "role": role, "content": content }));
    out.collect()
}

#[derive(Debug, PartialEq, Eq)]
pub struct Written {
    pub name: String,
    pub arguments: String,
}

/// Takes tool calls out of streamed text.
#[derive(Default)]
pub struct TagSplitter {
    inside: bool,
    /// Text that might be part of a tag, or a call still arriving.
    held: String,
    calls: Vec<Written>,
}

fn parse(text: &str) -> Written {
    let parsed: Option<Value> = serde_json::from_str(text.trim()).ok();
    let name = parsed.as_ref().and_then(|v| v["name"].as_str());
    match (name, &parsed) {
        (Some(name), Some(v)) => Written {
            name: name.to_owned(),
            arguments: match &v["arguments"] {
                Value::Null => "{}".into(),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            },
        },
        // Passed on, so that the model is told what was wrong.
        _ => Written {
            name: String::new(),
            arguments: text.trim().to_owned(),
        },
    }
}

impl TagSplitter {
    /// Returns the text that is certainly not a tool call.
    pub fn push(&mut self, text: &str) -> String {
        self.held.push_str(text);
        let mut out = String::new();
        loop {
            let tag = if self.inside { CLOSE } else { OPEN };
            if let Some(at) = self.held.find(tag) {
                let rest = self.held.split_off(at + tag.len());
                self.held.truncate(at);
                let before = std::mem::replace(&mut self.held, rest);
                if self.inside {
                    self.calls.push(parse(&before));
                } else {
                    out.push_str(&before);
                }
                self.inside = !self.inside;
            } else {
                if !self.inside {
                    let keep = (1..tag.len())
                        .rev()
                        .find(|n| self.held.ends_with(&tag[..*n]));
                    let rest = self.held.split_off(self.held.len() - keep.unwrap_or(0));
                    out.push_str(&std::mem::replace(&mut self.held, rest));
                }
                return out;
            }
        }
    }

    /// The remaining text, and all calls. The closing tag may be missing,
    /// because some servers treat it as the end of the answer.
    pub fn finish(mut self) -> (String, Vec<Written>) {
        if self.inside && !self.held.trim().is_empty() {
            self.calls.push(parse(&self.held));
            self.held.clear();
        }
        (self.held, self.calls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_found_wherever_the_text_is_split() {
        let input = "Hé <b> <tool_call>\n{\"name\":\"a\",\"arguments\":{\"x\":\"</b>\"}}\n</tool_call>\
                     <tool_call>oops</tool_call> end <tool";
        let expected = [("a", "{\"x\":\"</b>\"}"), ("", "oops")];
        for (at, _) in input.char_indices() {
            let mut tags = TagSplitter::default();
            let mut text = tags.push(&input[..at]) + &tags.push(&input[at..]);
            let (rest, calls) = tags.finish();
            text += &rest;
            assert_eq!(text, "Hé <b>  end <tool", "split at {at}");
            let calls: Vec<_> = calls
                .iter()
                .map(|c| (c.name.as_str(), c.arguments.as_str()))
                .collect();
            assert_eq!(calls, expected);
        }
        let mut tags = TagSplitter::default();
        assert_eq!(tags.push("<tool_call>{\"name\":\"b\"}"), "");
        let call = Written {
            name: "b".into(),
            arguments: "{}".into(),
        };
        assert_eq!(tags.finish(), (String::new(), vec![call]));
    }

    #[test]
    fn a_conversation_with_tools_is_written_out_with_alternating_roles() {
        let mut assistant = ChatMessage::new("assistant", "Let me look.");
        assistant.tool_calls.push(crate::ToolCall {
            id: "1".into(),
            name: "find".into(),
            arguments: "{\"q\":1}".into(),
        });
        let conversation = [
            ChatMessage::new("system", "Be kind."),
            ChatMessage::new("user", "hi"),
            assistant,
            ChatMessage::tool_output("1", "found"),
            ChatMessage::new("user", "thanks"),
        ];
        let tools = [ToolSpec {
            name: "find".into(),
            description: "Finds.".into(),
            parameters: json!({ "type": "object" }),
        }];
        let out = messages(&conversation, &tools);
        let roles: Vec<_> = out
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["system", "user", "assistant", "user"]);
        let text = |i: usize| out[i]["content"].as_str().unwrap();
        assert!(text(0).starts_with("Be kind.") && text(0).contains("\"name\":\"find\""));
        assert!(text(2).contains("<tool_call>\n{") && text(2).contains("\"q\":1"));
        assert!(text(3).contains("found") && text(3).ends_with("thanks"));
    }
}
