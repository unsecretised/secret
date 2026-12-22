//! Tools, memory, and profiles, through whole conversations.

use secret_db::memories::Memory;
use secret_db::profiles::Profile;
use secret_memory::{Author, CoreKind, MemoryError, NewMemory, NewProfile, Search, Space};

use super::*;

const GLOBAL: Space = Space {
    profile_id: None,
    global: true,
};

impl World {
    /// Asks and waits for the answer. Returns it with its events.
    async fn say(
        &self,
        actor: &Actor,
        profile_id: Option<Uuid>,
        text: &str,
    ) -> (Started, String, Vec<Event>) {
        let new = NewChat {
            text: Some(text.into()),
            profile_id,
            ..NewChat::default()
        };
        let run = self.engine.create_chat(actor, new, None).await.unwrap();
        let events = self.follow(actor, &run).await;
        let answer = last_body(&self.detail(actor, &run).await);
        (run, answer, events)
    }

    async fn remember(&self, actor: &Actor, profile_id: Option<Uuid>, text: &str) -> Memory {
        let new = NewMemory {
            profile_id,
            title: None,
            body: text.into(),
            author: Author::User,
            source_chat_id: None,
        };
        let added = self.engine.memory().add(actor, new).await.unwrap();
        self.engine.memory_changed();
        added
    }

    async fn profile(&self, actor: &Actor, name: &str, global: bool) -> Profile {
        let new = NewProfile {
            name: name.into(),
            description: format!("About {name}."),
            model_id: None,
            uses_global_memory: global,
            tools: None,
            skills: None,
            mcp_servers: None,
        };
        self.engine.memory().add_profile(actor, new).await.unwrap()
    }

    async fn find(&self, actor: &Actor, space: Space, query: &str) -> Vec<String> {
        self.find_in(actor, space, query, &["fact", "document", "chat"])
            .await
    }

    async fn facts(&self, actor: &Actor, space: Space, query: &str) -> Vec<String> {
        self.find_in(actor, space, query, &["fact"]).await
    }

    async fn find_in(
        &self,
        actor: &Actor,
        space: Space,
        query: &str,
        sources: &[&str],
    ) -> Vec<String> {
        let search = Search {
            query,
            sources: sources.iter().map(|s| s.to_string()).collect(),
            except_chat: None,
            limit: 10,
        };
        let hits = self
            .engine
            .memory()
            .search(actor, space, search)
            .await
            .unwrap();
        hits.into_iter().map(|h| h.body).collect()
    }

    /// The last request to a chat model, as (system prompt, last message).
    fn sent(&self) -> (String, String) {
        let requests = self.mock.requests();
        let sent = requests
            .iter()
            .rev()
            .find(|r| r["messages"].is_array())
            .unwrap();
        let messages = sent["messages"].as_array().unwrap();
        let text = |m: &Value| m["content"].as_str().unwrap().to_owned();
        (text(&messages[0]), text(messages.last().unwrap()))
    }

    async fn indexed(&self, actor: &Actor) {
        wait(async || {
            let (pieces, done, active, next) =
                self.engine.memory().index_status(actor).await.unwrap();
            pieces > 0 && pieces == done && active.is_some() && next.is_none()
        })
        .await;
    }
}

fn outputs(events: &[Event]) -> Vec<(bool, String)> {
    let outputs = events.iter().filter(|e| e.kind == "tool_output");
    outputs
        .map(|e| {
            (
                e.data["ok"] == json!(true),
                e.data["text"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_assistant_remembers_corrects_and_forgets() {
    for model in ["caller", "caller-text"] {
        let w = World::new(&[model], Some(4)).await;
        let memory = w.engine.memory();
        let (run, answer, events) = w
            .say(
                &w.bob,
                None,
                r#"call add_memory {"text":"Bob plays the cello"}"#,
            )
            .await;
        assert!(
            answer.contains("Done: ") && answer.contains("Saved with id"),
            "{model}: {answer}"
        );
        let kinds = kinds(&events);
        assert!(
            kinds.windows(2).any(|k| k == ["tool_start", "tool_output"]),
            "{kinds:?}"
        );
        let detail = w.detail(&w.bob, &run).await;
        let parts = detail.visible()[1].parts.to_string();
        assert!(parts.contains("tool_call") && parts.contains("tool_output"));

        let saved = memory
            .memories(&w.bob, None, None, false, None, 10)
            .await
            .unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(
            (saved[0].author.as_str(), saved[0].source_chat_id),
            ("agent", Some(run.chat_id))
        );

        // Another chat is told, and says so.
        w.set("memory.recall_past_chats", json!(false)).await;
        let (run, _, events) = w.say(&w.bob, None, "which cello strings are best").await;
        let found = events.iter().find(|e| e.kind == "memory").unwrap();
        assert_eq!(found.data["items"][0]["id"], json!(saved[0].id));
        let (_, asked) = w.sent();
        assert!(asked.starts_with("<memory>") && asked.contains("Bob plays the cello"));
        assert!(asked.ends_with("which cello strings are best"));
        let uses = memory.uses(&w.bob, run.message_id.unwrap()).await.unwrap();
        assert_eq!((uses.len(), uses[0].id), (1, saved[0].id));
        assert!(
            memory
                .memory(&w.bob, saved[0].id)
                .await
                .unwrap()
                .last_used_at
                .is_some()
        );
        assert!(
            memory
                .uses(&w.ann, run.message_id.unwrap())
                .await
                .unwrap()
                .is_empty()
        );

        // What has changed is superseded, not kept beside the new fact.
        let id = saved[0].id;
        w.say(
            &w.bob,
            None,
            &format!(r#"call update_memory {{"id":"{id}","text":"Bob plays the viola"}}"#),
        )
        .await;
        let old = memory.memory(&w.bob, id).await.unwrap();
        let new = memory
            .memory(&w.bob, old.replaced_by.unwrap())
            .await
            .unwrap();
        assert!(old.retired_at.is_some() && new.body == "Bob plays the viola");
        assert_eq!(
            w.facts(&w.bob, GLOBAL, "bob plays").await.first(),
            Some(&new.body)
        );
        assert!(
            !w.facts(&w.bob, GLOBAL, "bob plays")
                .await
                .contains(&old.body)
        );

        // Forgetting can be undone by the user.
        w.say(
            &w.bob,
            None,
            &format!(r#"call delete_memory {{"id":"{}"}}"#, new.id),
        )
        .await;
        assert!(
            memory
                .memories(&w.bob, None, None, false, None, 10)
                .await
                .unwrap()
                .is_empty()
        );
        memory.restore(&w.bob, new.id).await.unwrap();
        assert!(w.facts(&w.bob, GLOBAL, "viola").await.contains(&new.body));
    }
}

#[tokio::test]
async fn wrong_calls_are_explained_and_rounds_are_limited() {
    let w = World::new(&["caller"], Some(4)).await;
    let calls = [
        "call no_such_tool {}",
        "call add_memory {\"text\":5}",
        "call add_memory {\"text\":\"x\",\"extra\":1}",
        "call add_memory {broken",
        "call read_memory {\"id\":\"00000000-0000-0000-0000-000000000000\"}",
        "call rename_chat {\"title\":\"Renamed\"}",
    ];
    let (run, _, events) = w.say(&w.bob, None, &calls.join("\n")).await;
    let got = outputs(&events);
    let expected = [
        "There is no tool",
        "/text",
        "extra",
        "not valid JSON",
        "no such memory",
        "Renamed",
    ];
    assert_eq!(got.len(), expected.len());
    for ((ok, text), expected) in got.iter().zip(expected) {
        assert!(text.contains(expected), "{text}");
        assert_eq!(*ok, expected == "Renamed");
    }
    let detail = w.detail(&w.bob, &run).await;
    assert_eq!(detail.chat().title, "Renamed");

    w.set("chat.max_tool_rounds", json!(0)).await;
    let (_, answer, events) = w
        .say(&w.bob, None, "call rename_chat {\"title\":\"No\"}")
        .await;
    assert_eq!(
        (answer.as_str(), outputs(&events).len()),
        ("Using tools.", 0)
    );
}

#[tokio::test]
async fn profiles_and_people_do_not_see_each_others_memory() {
    let w = World::new(&["caller"], Some(4)).await;
    let memory = w.engine.memory();
    let work = w.profile(&w.bob, "work", true).await;
    let secret = w.profile(&w.bob, "secret", false).await;
    let global = w.remember(&w.bob, None, "pineapple is global").await;
    let at_work = w.remember(&w.bob, Some(work.id), "pineapple is work").await;
    w.remember(&w.bob, Some(secret.id), "pineapple is secret")
        .await;
    w.remember(&w.ann, None, "pineapple is anns").await;

    for (profile, expected) in [
        (None, vec!["pineapple is global"]),
        (
            Some(work.id),
            vec!["pineapple is global", "pineapple is work"],
        ),
        (Some(secret.id), vec!["pineapple is secret"]),
    ] {
        let space = memory.space(&w.bob, profile).await.unwrap();
        let mut found = w.facts(&w.bob, space, "pineapple").await;
        found.sort();
        assert_eq!(found, expected);
        // The same in a conversation, for recall and for tools.
        let (_, answer, _) = w
            .say(
                &w.bob,
                profile,
                r#"call search_memory {"query":"pineapple","sources":["fact"]}"#,
            )
            .await;
        let all = ["global", "work", "secret", "anns"].map(|p| format!("pineapple is {p}"));
        for text in all {
            assert_eq!(
                answer.contains(&text),
                expected.contains(&text.as_str()),
                "{answer}"
            );
        }
    }
    // Knowing an id is not enough.
    for id in [global.id, at_work.id] {
        for tool in ["read_memory", "delete_memory"] {
            let (_, _, events) = w
                .say(
                    &w.bob,
                    Some(secret.id),
                    &format!(r#"call {tool} {{"id":"{id}"}}"#),
                )
                .await;
            assert!(!outputs(&events)[0].0);
        }
    }
    let (_, _, events) = w
        .say(
            &w.bob,
            Some(secret.id),
            r#"call add_memory {"text":"leak","global":true}"#,
        )
        .await;
    assert!(!outputs(&events)[0].0);
    assert!(matches!(
        memory.space(&w.ann, Some(work.id)).await,
        Err(MemoryError::NotFound(_))
    ));
    let theirs = NewChat {
        profile_id: Some(work.id),
        ..NewChat::default()
    };
    assert!(w.engine.create_chat(&w.ann, theirs, None).await.is_err());

    // New memories go to the active profile, and past chats stay in theirs.
    let (_, _, _) = w
        .say(
            &w.bob,
            Some(work.id),
            r#"call add_memory {"text":"mango here"}"#,
        )
        .await;
    let saved = memory
        .memories(&w.bob, Some(work.id), None, false, None, 1)
        .await
        .unwrap();
    assert_eq!(saved[0].body, "mango here");
    wait(async || {
        w.find(
            &w.bob,
            memory.space(&w.bob, Some(work.id)).await.unwrap(),
            "mango",
        )
        .await
        .len()
            > 1
    })
    .await;
    assert!(w.find(&w.bob, GLOBAL, "mango").await.is_empty());
}

#[tokio::test]
async fn a_profile_shapes_the_assistant() {
    let w = World::new(&["caller"], Some(4)).await;
    let memory = w.engine.memory();
    let set = async |profile: Option<Uuid>, kind, text: &str| {
        memory
            .change_core(&w.bob, profile, kind, Author::User, |_| Ok(text.into()))
            .await
    };
    set(None, CoreKind::Soul, "You are Global.").await.unwrap();
    set(None, CoreKind::Rules, "Rule one.").await.unwrap();
    let joined = w.profile(&w.bob, "joined", true).await;
    let alone = w.profile(&w.bob, "alone", false).await;
    set(Some(joined.id), CoreKind::Rules, "Rule two.")
        .await
        .unwrap();
    set(Some(alone.id), CoreKind::Soul, "You are Alone.")
        .await
        .unwrap();

    w.say(&w.bob, Some(joined.id), "hi").await;
    let (system, _) = w.sent();
    assert!(
        system.starts_with("You are Global.") && system.contains("Rule one.\n\nRule two."),
        "{system}"
    );
    assert!(system.contains("About joined."));
    w.say(&w.bob, Some(alone.id), "hi").await;
    let (system, _) = w.sent();
    assert!(
        system.starts_with("You are Alone.") && !system.contains("Rule"),
        "{system}"
    );

    // The assistant can change its rules when asked, up to the limit.
    let edit = r#"call edit_core_memory {"document":"rules","old_text":"one","new_text":"1"}"#;
    w.say(&w.bob, None, edit).await;
    let core = memory.core(&w.bob, None).await.unwrap();
    let rules = core.iter().find(|c| c.kind == "rules").unwrap();
    assert_eq!(
        (rules.body.as_str(), rules.author.as_str()),
        ("Rule 1.", "agent")
    );
    let long = set(None, CoreKind::Rules, &"long ".repeat(3000)).await;
    assert!(
        matches!(long, Err(MemoryError::CoreTooLong { .. })),
        "{long:?}"
    );

    // A profile's list of tools is the most it gets.
    let changes = secret_memory::ProfileChanges {
        tools: Some(Some(vec!["search_memory".into()])),
        ..Default::default()
    };
    memory
        .change_profile(&w.bob, alone.id, changes)
        .await
        .unwrap();
    let (_, _, events) = w
        .say(&w.bob, Some(alone.id), "call rename_chat {\"title\":\"x\"}")
        .await;
    assert!(!outputs(&events)[0].0);
    let offered = w.mock.requests().pop().unwrap()["tools"].clone();
    assert_eq!(offered.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_chat_without_memory_neither_reads_nor_writes_it() {
    let w = World::new(&["caller"], Some(4)).await;
    let memory = w.engine.memory();
    let rules = |_: &str| Ok("Always rhyme.".into());
    memory
        .change_core(&w.bob, None, CoreKind::Rules, Author::User, rules)
        .await
        .unwrap();
    w.remember(&w.bob, None, "bob likes kiwis").await;
    let new = NewChat {
        text: Some("kiwis?\ncall add_memory {\"text\":\"leak\"}".into()),
        no_memory: true,
        ..NewChat::default()
    };
    let run = w.engine.create_chat(&w.bob, new, None).await.unwrap();
    let events = w.follow(&w.bob, &run).await;
    assert!(!outputs(&events)[0].0 && !kinds(&events).contains(&"memory"));
    let requests = w.mock.requests();
    assert!(
        requests
            .iter()
            .all(|r| !r.to_string().contains("likes kiwis") && !r.to_string().contains("rhyme"))
    );
    assert!(
        memory
            .uses(&w.bob, run.message_id.unwrap())
            .await
            .unwrap()
            .is_empty()
    );

    // Its branches do not either.
    let branch = w
        .engine
        .branch(&w.bob, run.message_id.unwrap(), None)
        .await
        .unwrap();
    assert!(!w.detail(&w.bob, &branch).await.chat().memory);
    // An ordinary chat is indexed after it, so it would have been by then.
    w.say(&w.bob, None, "ordinary papaya").await;
    wait(async || !w.find(&w.bob, GLOBAL, "papaya").await.is_empty()).await;
    assert_eq!(w.find(&w.bob, GLOBAL, "kiwis").await, ["bob likes kiwis"]);
}

#[tokio::test]
async fn past_chats_are_found_until_they_are_deleted() {
    let w = World::new(&["echo"], Some(4)).await;
    let (first, ..) = w.say(&w.bob, None, "the walrus sleeps").await;
    wait(async || !w.find(&w.bob, GLOBAL, "walrus").await.is_empty()).await;
    // Copies do not crowd out other results.
    w.engine
        .branch(&w.bob, first.message_id.unwrap(), None)
        .await
        .unwrap();
    let (_, _, events) = w.say(&w.bob, None, "where was that walrus").await;
    let found = events.iter().find(|e| e.kind == "memory").unwrap();
    assert_eq!(found.data["items"].as_array().unwrap().len(), 1);
    assert_eq!(found.data["items"][0]["source"], "chat");

    for chat in w
        .engine
        .chats(&w.bob, false, None, None, None, 10)
        .await
        .unwrap()
    {
        w.engine.delete_chat(&w.bob, chat.id).await.unwrap();
    }
    assert!(w.find(&w.bob, GLOBAL, "walrus").await.is_empty());
}

#[tokio::test]
async fn memory_is_found_by_meaning_and_survives_a_new_model() {
    let w = World::new(&["echo"], Some(4)).await;
    let memory = w.engine.memory();
    w.remember(&w.bob, None, "his cat is grey").await;
    let odd = w.remember(&w.bob, None, "unembeddable but true").await;
    assert!(
        w.find(&w.bob, GLOBAL, "feline").await.is_empty(),
        "no embedding model yet"
    );

    w.assign(Role::Embeddings, &["text-embed"]).await;
    w.engine.memory_changed();
    w.indexed(&w.bob).await;
    assert_eq!(w.find(&w.bob, GLOBAL, "feline").await, ["his cat is grey"]);
    // What the model refuses can still be found by its words.
    assert_eq!(w.find(&w.bob, GLOBAL, "true").await, [odd.body]);
    // Only the owner's text is compared.
    w.remember(&w.ann, None, "my feline is black").await;
    w.indexed(&w.ann).await;
    assert_eq!(w.find(&w.bob, GLOBAL, "feline").await, ["his cat is grey"]);

    // Until the new model has read everything, the old one is used.
    let old = w.model("text-embed").await;
    w.assign(Role::Embeddings, &["text-embed-2"]).await;
    let status = memory.index_status(&w.bob).await.unwrap();
    assert_eq!(
        (status.2, status.3),
        (Some(old), Some(w.model("text-embed-2").await))
    );
    assert_eq!(w.find(&w.bob, GLOBAL, "feline").await, ["his cat is grey"]);
    w.engine.memory_changed();
    w.indexed(&w.bob).await;
    assert_eq!(w.find(&w.bob, GLOBAL, "feline").await, ["his cat is grey"]);

    // Changed text is embedded again.
    let cat = memory
        .memories(&w.bob, None, None, false, None, 10)
        .await
        .unwrap()
        .pop()
        .unwrap();
    memory
        .edit(&w.bob, cat.id, None, Some("his dog is grey".into()))
        .await
        .unwrap();
    w.engine.memory_changed();
    w.indexed(&w.bob).await;
    assert!(w.find(&w.bob, GLOBAL, "feline").await.is_empty());

    // Reranking has the last word on order, and may fail.
    w.remember(&w.bob, None, "grey grey grey").await;
    w.remember(&w.bob, None, "grey TOP and many other words here")
        .await;
    assert_ne!(
        w.find(&w.bob, GLOBAL, "grey").await[0],
        "grey TOP and many other words here"
    );
    w.assign(Role::Reranking, &["rerank"]).await;
    assert_eq!(
        w.find(&w.bob, GLOBAL, "grey").await[0],
        "grey TOP and many other words here"
    );
    w.assign(Role::Reranking, &["broken"]).await;
    assert_eq!(w.find(&w.bob, GLOBAL, "grey").await.len(), 3);
}

#[tokio::test]
async fn long_documents_are_found_and_read_in_parts() {
    let w = World::new(&["caller"], Some(4)).await;
    let memory = w.engine.memory();
    let mut text: String = (0..3000).map(|i| format!("Line number {i}.\n")).collect();
    text.push_str("The vault code is tangerine.");
    let new = NewMemory {
        profile_id: None,
        title: Some("Handbook".into()),
        body: text.clone(),
        author: Author::User,
        source_chat_id: None,
    };
    let document = memory.add(&w.bob, new).await.unwrap();
    let found = w.find(&w.bob, GLOBAL, "tangerine").await;
    assert_eq!(found.len(), 1);
    assert!(found[0].starts_with("Handbook\n") && found[0].len() < 2000);
    let last = text.chars().count() - 28;
    let ask = format!(
        r#"call read_memory {{"id":"{}","offset":{last}}}"#,
        document.id
    );
    let (_, answer, _) = w.say(&w.bob, None, &ask).await;
    assert!(
        answer.contains("tangerine") && !answer.contains("next_offset") && !answer.contains("Line")
    );
    memory.delete(&w.bob, document.id).await.unwrap();
    assert!(
        !w.find(&w.bob, GLOBAL, "tangerine")
            .await
            .iter()
            .any(|t| t.starts_with("Handbook"))
    );
}
