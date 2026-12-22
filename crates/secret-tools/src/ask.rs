//! Asking the user something. The chat waits for the answer, so nothing here
//! runs: the engine stores the questions and later passes on the answers.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Check, Tool, ToolError};

pub const NAME: &str = "ask_user";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// One of the options.
    Single,
    /// One or more of the options.
    Multiple,
    /// Text.
    Open,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub question: String,
    pub kind: Kind,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub choices: Vec<String>,
    /// The answer to an open question, or something else than the options.
    pub text: Option<String>,
}

pub(crate) fn tools() -> Vec<Tool> {
    vec![Tool {
        name: NAME,
        description: "Ask the user one or more questions and wait for the answers. Only when you cannot go on without knowing. The user can always answer in their own words instead of choosing.",
        properties: json!({
            "questions": {
                "type": "array", "minItems": 1, "maxItems": 10,
                "items": {
                    "type": "object",
                    "properties": {
                        "question": { "type": "string", "minLength": 1, "maxLength": 2000 },
                        "kind": { "enum": ["single", "multiple", "open"], "description": "Choose one option, choose several, or answer freely." },
                        "options": { "type": "array", "maxItems": 20, "uniqueItems": true, "items": { "type": "string", "minLength": 1, "maxLength": 300 }, "description": "At least two, unless the question is open." },
                    },
                    "required": ["question", "kind"], "additionalProperties": false,
                },
            },
        }),
        required: &["questions"],
        uses_memory: false,
        runs_code: false,
        check: Check::free,
        run: |_, _| {
            Box::pin(async {
                let message = "Questions cannot be asked from code. Call ask_user directly.";
                Err(ToolError::Said(message.into()))
            })
        },
    }]
}

/// What the schema cannot say.
pub fn check(arguments: &Value) -> Result<(), ToolError> {
    let questions: Vec<Question> = crate::arguments(arguments["questions"].clone())?;
    for q in &questions {
        if (q.kind == Kind::Open) != q.options.is_empty() || q.options.len() == 1 {
            let message = "A single or multiple choice needs at least two options, and an open question has none.";
            return Err(ToolError::Said(message.into()));
        }
    }
    Ok(())
}

/// Checks a user's answers. Says what is wrong with them, if anything.
pub fn check_answers(questions: &[Question], answers: &[Answer]) -> Result<(), String> {
    if questions.len() != answers.len() {
        return Err(format!(
            "give {} answers, one for each question",
            questions.len()
        ));
    }
    for (i, (q, a)) in questions.iter().zip(answers).enumerate() {
        let problem = |what: &str| Err(format!("answer {}: {what}", i + 1));
        let text = a.text.as_deref().unwrap_or("").trim();
        if text.chars().count() > 20_000 {
            return problem("the text is longer than 20,000 characters");
        }
        if let Some(unknown) = a.choices.iter().find(|c| !q.options.contains(c)) {
            return problem(&format!("{unknown} is not one of the options"));
        }
        if text.is_empty() && a.choices.is_empty() {
            return problem("it is empty");
        }
        if q.kind == Kind::Single && a.choices.len() > 1 {
            return problem("only one option can be chosen");
        }
    }
    Ok(())
}

/// The answers for the model.
pub fn describe(questions: &Value, answers: &Value) -> String {
    let questions = questions.as_array().into_iter().flatten();
    let answers = answers.as_array().into_iter().flatten();
    let pairs = questions.zip(answers).map(|(q, a)| {
        let mut pair = json!({ "question": q["question"] });
        if a["choices"].as_array().is_some_and(|c| !c.is_empty()) {
            pair["chosen"] = a["choices"].clone();
        }
        if a["text"].as_str().is_some_and(|t| !t.trim().is_empty()) {
            pair["said"] = a["text"].clone();
        }
        pair
    });
    Value::Array(pairs.collect()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_must_fit_their_questions() {
        let q = |kind, options: &[&str]| Question {
            question: "?".into(),
            kind,
            options: options.iter().map(|o| o.to_string()).collect(),
        };
        let a = |choices: &[&str], text: &str| Answer {
            choices: choices.iter().map(|c| c.to_string()).collect(),
            text: Some(text.into()),
        };
        let single = q(Kind::Single, &["a", "b"]);
        let several = q(Kind::Multiple, &["a", "b"]);
        let open = q(Kind::Open, &[]);
        for (question, answer, fits) in [
            (&single, a(&["a"], ""), true),
            (&single, a(&["a", "b"], ""), false),
            (&single, a(&["c"], ""), false),
            (&single, a(&[], "neither"), true),
            (&several, a(&["a", "b"], "and more"), true),
            (&several, a(&[], " "), false),
            (&open, a(&[], "words"), true),
            (&open, a(&["a"], ""), false),
        ] {
            let result = check_answers(
                std::slice::from_ref(question),
                std::slice::from_ref(&answer),
            );
            assert_eq!(result.is_ok(), fits, "{question:?} {answer:?}");
        }
        assert!(check_answers(&[open], &[]).is_err());
        let bad = json!({ "questions": [{ "question": "?", "kind": "single" }] });
        assert!(check(&bad).is_err());
    }
}
