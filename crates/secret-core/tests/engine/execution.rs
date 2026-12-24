//! Running code, asking for approval, and telling chats what happened.
//! Ann may use this machine. Bob gets a sandbox, where `container` is set up.

use secret_core::Decision;
use secret_db::execution::Approval;
use secret_exec::Sandboxes;
use secret_tools::{NewCustomTool, NewSecret, Policy};

use super::*;

const IMAGE: &str = "docker.io/library/python:3.14-slim-trixie";

pub fn yes() -> Decision {
    Decision {
        approve: true,
        note: None,
        always: false,
    }
}

pub fn call(tool: &str, arguments: Value) -> String {
    format!("call {tool} {arguments}")
}

fn shell(command: &str) -> String {
    call("run_command", json!({ "command": command }))
}

/// Whether sandbox tests can run here. `SECRET_TEST_SANDBOX` insists on it.
pub async fn has_sandbox() -> bool {
    if let Err(error) = Sandboxes::check(IMAGE).await {
        eprintln!("SKIPPED sandbox test: {error}");
        assert!(
            std::env::var_os("SECRET_TEST_SANDBOX").is_none(),
            "sandbox required"
        );
        return false;
    }
    true
}

pub async fn use_small_image(w: &World) {
    w.settings
        .set(
            &w.ann,
            &Target::SYSTEM,
            "sandbox.image",
            Some(json!(IMAGE)),
            true,
        )
        .await
        .unwrap();
    w.set("sandbox.memory_mb", json!(512)).await;
    w.set("sandbox.disk_gb", json!(1)).await;
}

impl World {
    pub async fn reply(&self, actor: &Actor, chat: &Started, text: &str) -> Started {
        let sent = self
            .engine
            .send_message(actor, chat.chat_id, text, None, None);
        sent.await.unwrap()
    }

    async fn asked(&self, actor: &Actor, run: &Started) -> Vec<Approval> {
        self.reaches(actor, run, "waiting").await;
        self.engine.approvals(actor).await.unwrap()
    }

    pub async fn allow(&self, actor: &Actor, tool: &str) {
        let set = self
            .engine
            .set_tool_policy(actor, None, None, tool, Some(Policy::Allow));
        set.await.unwrap();
    }

    /// Asks, waits for the end, and returns what was said last.
    pub async fn result(&self, actor: &Actor, text: &str) -> String {
        let run = self.ask(actor, text).await;
        self.follow(actor, &run).await;
        last_body(&self.detail(actor, &run).await)
    }

    async fn answers(&self, actor: &Actor, run: &Started) -> usize {
        let detail = self.detail(actor, run).await;
        let all = detail.visible();
        all.iter()
            .filter(|m| m.role == "assistant" && m.status == "complete")
            .count()
    }
}

#[tokio::test]
async fn code_on_this_machine_waits_for_approval_without_taking_a_place() {
    let w = World::new(&["caller"], Some(1)).await;
    let mark = w.data.path().join("mark");
    let both = format!(
        "{}\n{}",
        shell(&format!("touch '{}'; echo one", mark.display())),
        shell("echo two")
    );
    let run = w.ask(&w.ann, &both).await;
    let asked = w.asked(&w.ann, &run).await;
    assert_eq!(asked.len(), 2);
    assert!(asked[0].arguments.contains("echo one") && asked[0].reason.contains("this machine"));
    assert!(!mark.exists(), "nothing runs before it is approved");
    assert!(w.engine.approvals(&w.bob).await.unwrap().is_empty());
    let other = w.engine.decide(&w.bob, asked[0].id, yes()).await;
    assert!(matches!(other, Err(CoreError::NotFound(_))));

    // The only place in the queue is free in the meantime.
    assert!(w.result(&w.bob, "hello").await.starts_with("Using"));
    let busy = w
        .engine
        .send_message(&w.ann, run.chat_id, "more", None, None)
        .await;
    assert!(matches!(busy, Err(CoreError::Busy)));

    w.engine.decide(&w.ann, asked[0].id, yes()).await.unwrap();
    assert_eq!(w.state(&w.ann, &run).await, "waiting", "one is still open");
    assert!(!mark.exists());
    let no = Decision {
        approve: false,
        note: Some("not that one".into()),
        always: false,
    };
    w.engine.decide(&w.ann, asked[1].id, no).await.unwrap();
    assert!(matches!(
        w.engine.decide(&w.ann, asked[1].id, yes()).await,
        Err(CoreError::Decided)
    ));
    let events = w.follow(&w.ann, &run).await;
    assert_eq!(events.last().unwrap().data["status"], "complete");
    let body = last_body(&w.detail(&w.ann, &run).await);
    assert!(
        body.contains("one\n[Exit code 0]") && body.contains("They said: not that one"),
        "{body}"
    );
    assert!(mark.exists() && !body.contains("two\n["));
    let answer = w.detail(&w.ann, &run).await.visible()[1].parts.clone();
    let kinds: Vec<&str> = answer
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "text",
            "tool_call",
            "tool_call",
            "tool_output",
            "tool_output",
            "text"
        ]
    );

    // "Always" holds for this chat only.
    let run = w.reply(&w.ann, &run, &shell("echo three")).await;
    let id = w.asked(&w.ann, &run).await[0].id;
    w.engine
        .decide(
            &w.ann,
            id,
            Decision {
                always: true,
                ..yes()
            },
        )
        .await
        .unwrap();
    w.follow(&w.ann, &run).await;
    let run = w.reply(&w.ann, &run, &shell("echo four")).await;
    w.follow(&w.ann, &run).await;
    assert!(last_body(&w.detail(&w.ann, &run).await).contains("four\n[Exit code 0]"));
    let elsewhere = w.ask(&w.ann, &shell("echo five")).await;
    assert_eq!(w.asked(&w.ann, &elsewhere).await.len(), 1);
}

#[tokio::test]
async fn waiting_survives_a_restart_and_can_be_stopped() {
    let w = World::new(&["caller"], Some(4)).await;
    let run = w.ask(&w.ann, &shell("echo later")).await;
    let stopped = w.ask(&w.ann, &shell("echo never")).await;
    w.reaches(&w.ann, &run, "waiting").await;
    let asked = w.asked(&w.ann, &stopped).await;
    assert_eq!(
        w.engine
            .stop(&w.ann, stopped.run_id.unwrap())
            .await
            .unwrap()
            .state,
        "stopped"
    );
    let detail = w.detail(&w.ann, &stopped).await;
    assert!(
        detail.visible()[1].body.starts_with("Using tools"),
        "what it said is kept"
    );
    assert_eq!(detail.visible()[1].parts[2]["text"], "Not run.");
    let too_late = asked
        .iter()
        .find(|a| a.run_id == stopped.run_id.unwrap())
        .unwrap();
    assert!(matches!(
        w.engine.decide(&w.ann, too_late.id, yes()).await,
        Err(CoreError::Decided)
    ));

    w.engine.shut_down().await;
    let (engine, _) = build(&w.db, &w.load, &w.data);
    engine.start().await.unwrap();
    assert_eq!(w.state(&w.ann, &run).await, "waiting");
    let asked = engine.approvals(&w.ann).await.unwrap();
    assert_eq!(asked.len(), 1);
    engine.decide(&w.ann, asked[0].id, yes()).await.unwrap();
    wait(async || w.state(&w.ann, &run).await == "complete").await;
    let detail = engine.chat_detail(&w.ann, run.chat_id).await.unwrap();
    assert!(last_body(&detail).contains("later\n[Exit code 0]"));
    engine.shut_down().await;
}

#[tokio::test]
async fn an_approval_holds_only_for_what_was_shown() {
    let w = World::new(&["caller"], Some(4)).await;
    let tool = |code: &str| NewCustomTool {
        name: "greet".into(),
        description: "Greets.".into(),
        parameters: json!({ "type": "object", "properties": { "who": { "type": "string" } }, "required": ["who"] }),
        code: code.into(),
        secrets: Vec::new(),
        profile_id: None,
        by_agent: false,
    };
    let save = |code| w.engine.save_custom_tool(&w.ann, tool(code));
    save("def run(who): return 'hello ' + who").await.unwrap();
    let greet = call("greet", json!({ "who": "you" }));
    let run = w.ask(&w.ann, &greet).await;
    let asked = w.asked(&w.ann, &run).await;
    assert!(asked[0].reason.starts_with("Version 1"));
    save("def run(who): return 'goodbye ' + who").await.unwrap();
    w.engine.decide(&w.ann, asked[0].id, yes()).await.unwrap();
    w.follow(&w.ann, &run).await;
    let body = last_body(&w.detail(&w.ann, &run).await);
    assert!(body.contains("has changed since it was approved"), "{body}");

    // A rule for the old code does not cover new code.
    w.allow(&w.ann, "greet").await;
    assert!(
        w.result(&w.ann, &greet)
            .await
            .contains("goodbye you\n[Exit code 0]")
    );
    w.engine
        .change_custom_tool(&w.ann, "greet", None, Some(1))
        .await
        .unwrap();
    let run = w.ask(&w.ann, &greet).await;
    assert_eq!(w.asked(&w.ann, &run).await.len(), 1);
    let versions = w
        .engine
        .custom_tool_versions(&w.ann, "greet")
        .await
        .unwrap();
    assert_eq!(
        versions.iter().map(|v| v.version).collect::<Vec<_>>(),
        [2, 1]
    );
    // A person can try it, also while it is off, and nobody else sees it.
    w.engine
        .change_custom_tool(&w.ann, "greet", Some(false), None)
        .await
        .unwrap();
    let tried = w
        .engine
        .test_custom_tool(&w.ann, "greet", &json!({ "who": "me" }))
        .await
        .unwrap();
    assert!(
        tried.ok && tried.content.contains("hello me"),
        "{}",
        tried.content
    );
    let wrong = w
        .engine
        .test_custom_tool(&w.ann, "greet", &json!({}))
        .await
        .unwrap();
    assert!(!wrong.ok && wrong.content.contains("Wrong arguments"));
    assert!(w.engine.custom_tool(&w.bob, "greet").await.is_err());
    assert!(
        w.result(&w.ann, &greet)
            .await
            .contains("no tool named greet")
    );
}

#[tokio::test]
async fn python_uses_tools_under_the_same_rules() {
    let w = World::new(&["caller"], Some(4)).await;
    w.allow(&w.ann, "run_python").await;
    let code = "import secret\nprint(secret.add_memory(text='The boat is blue'))\nfor tool, args in [('run_command', {'command': 'id'}), ('change_setting', {'key': 'execution.use_sandbox', 'value': True, 'scope': 'user'}), ('nonsense', {})]:\n    try: print('DID', secret.call(tool, **args))\n    except secret.ToolError as e: print('no:', e)";
    let body = w
        .result(&w.ann, &call("run_python", json!({ "code": code })))
        .await;
    assert!(body.contains("Saved") && !body.contains("DID"), "{body}");
    assert!(body.contains("cannot be used from code") && body.contains("no tool named nonsense"));
    let found = w
        .result(&w.ann, &call("search_memory", json!({ "query": "boat" })))
        .await;
    assert!(found.contains("The boat is blue"));

    // A ban works for code as well.
    let ban = w
        .engine
        .set_tool_policy(&w.ann, None, None, "add_memory", Some(Policy::Deny));
    ban.await.unwrap();
    let body = w
        .result(&w.ann, &call("run_python", json!({ "code": code })))
        .await;
    assert!(
        body.contains("no tool named add_memory") || body.contains("Error"),
        "{body}"
    );
}

#[tokio::test]
async fn background_commands_continue_the_chat_but_not_forever() {
    let w = World::new(&["caller"], Some(4)).await;
    w.allow(&w.ann, "run_command").await;
    w.set("chat.max_automatic_turns", json!(2)).await;
    // What it prints makes this obedient model start it again.
    let again = json!({ "command": "cat again", "background": true });
    let files = w
        .data
        .path()
        .join("users")
        .join(w.ann.user_id.unwrap().to_string())
        .join("files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("again"), call("run_command", again.clone())).unwrap();
    let run = w.ask(&w.ann, &call("run_command", again)).await;
    w.follow(&w.ann, &run).await;
    wait(async || w.answers(&w.ann, &run).await == 3).await;
    // Every command has ended, and yet nothing more happens.
    let commands = w.engine.commands();
    wait(async || {
        commands
            .list(&w.ann, None, Some(true), None, 9)
            .await
            .unwrap()
            .is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(w.answers(&w.ann, &run).await, 3);
    let detail = w.detail(&w.ann, &run).await;
    let notice = detail.visible()[2].clone();
    assert_eq!(
        (notice.role.as_str(), notice.parts[0]["type"].as_str()),
        ("user", Some("notice"))
    );
    assert!(
        notice.parts[0]["text"]
            .as_str()
            .unwrap()
            .contains("[Exit code 0]")
    );
    assert!(notice.body.is_empty(), "not taken for the user's words");
    let edit = w
        .engine
        .edit_message(&w.ann, notice.id, "x", None, None)
        .await;
    assert!(matches!(edit, Err(CoreError::Invalid(_))));
    // The last one is reported once a person has spoken.
    std::fs::write(files.join("again"), "enough").unwrap();
    let before = detail.visible().len();
    let next = w.reply(&w.ann, &run, "hello").await;
    w.follow(&w.ann, &next).await;
    wait(async || w.detail(&w.ann, &run).await.visible().len() >= before + 4).await;
}

#[tokio::test]
async fn background_commands_can_be_stopped_and_are_never_run_twice() {
    let w = World::new(&["caller"], Some(4)).await;
    w.allow(&w.ann, "run_command").await;
    let long = |s: &str| {
        call(
            "run_command",
            json!({ "command": format!("echo started; sleep {s}"), "background": true }),
        )
    };
    let run = w.ask(&w.ann, &long("61")).await;
    w.follow(&w.ann, &run).await;
    let commands = w.engine.commands();
    let first = commands
        .list(&w.ann, Some(run.chat_id), Some(true), None, 9)
        .await
        .unwrap()[0]
        .clone();
    wait(async || commands.output(first.id, 0, 99).await.unwrap().0 == "started\n").await;
    // Another chat cannot reach it, and neither can another user.
    let id = json!({ "id": first.id });
    assert!(
        w.result(&w.ann, &call("read_command", id.clone()))
            .await
            .contains("no command with that id")
    );
    assert!(commands.get(&w.bob, first.id).await.unwrap().is_none());
    let next = w.reply(&w.ann, &run, &call("stop_command", id)).await;
    w.follow(&w.ann, &next).await;
    assert_eq!(
        commands.get(&w.ann, first.id).await.unwrap().unwrap().state,
        "stopped"
    );
    wait(async || w.answers(&w.ann, &run).await == 3).await;

    let next = w.reply(&w.ann, &run, &long("62")).await;
    w.follow(&w.ann, &next).await;
    w.engine.shut_down().await;
    let requests = w.mock.requests().len();
    let (engine, _) = build(&w.db, &w.load, &w.data);
    engine.start().await.unwrap();
    wait(async || w.mock.requests().len() > requests).await;
    let last = w.mock.requests().last().unwrap().to_string();
    assert!(
        last.contains("Interrupted because Secret stopped"),
        "{last}"
    );
    let all = engine
        .commands()
        .list(&w.ann, None, None, None, 9)
        .await
        .unwrap();
    assert_eq!(
        all.iter().map(|c| c.state.as_str()).collect::<Vec<_>>(),
        ["interrupted", "stopped"]
    );
    // Suspending a user ends all they have going.
    engine.halt_user(w.ann.user_id.unwrap()).await.unwrap();
    engine.shut_down().await;
}

#[tokio::test]
async fn security_settings_always_ask_and_rights_do_not_grow() {
    let w = World::new(&["caller"], Some(4)).await;
    w.allow(&w.ann, "change_setting").await;
    let change = |key: &str, value: Value, scope: &str| {
        call(
            "change_setting",
            json!({ "key": key, "value": value, "scope": scope }),
        )
    };
    let run = w
        .ask(
            &w.ann,
            &change("execution.use_sandbox", json!(true), "user"),
        )
        .await;
    let asked = w.asked(&w.ann, &run).await;
    assert!(asked[0].reason.contains("security"));
    w.engine.decide(&w.ann, asked[0].id, yes()).await.unwrap();
    w.follow(&w.ann, &run).await;
    assert!(last_body(&w.detail(&w.ann, &run).await).contains("Saved."));
    // Others cannot change what applies to everyone, even with approval.
    let run = w
        .ask(
            &w.bob,
            &change("queue.smoothing_seconds", json!(5), "system"),
        )
        .await;
    let asked = w.asked(&w.bob, &run).await;
    w.engine.decide(&w.bob, asked[0].id, yes()).await.unwrap();
    w.follow(&w.bob, &run).await;
    assert!(last_body(&w.detail(&w.bob, &run).await).contains("system.configure"));

    // A script's token may do less than its user, and so may its chats. This
    // one would run on this machine otherwise, which needs approval.
    w.settings
        .set(
            &w.ann,
            &Target::user(w.ann.user_id.unwrap()),
            "execution.use_sandbox",
            None,
            true,
        )
        .await
        .unwrap();
    w.settings
        .set(
            &w.ann,
            &Target::SYSTEM,
            "sandbox.image",
            Some(json!("docker.io/library/none:0")),
            true,
        )
        .await
        .unwrap();
    let limited = Actor::user(w.ann.user_id.unwrap());
    let body = w.result(&limited, &shell("echo hi")).await;
    assert!(
        body.contains("Could not run"),
        "never on this machine instead: {body}"
    );
}

#[tokio::test]
async fn others_run_code_in_their_sandbox() {
    if !has_sandbox().await {
        return;
    }
    let w = World::new(&["caller"], Some(4)).await;
    use_small_image(&w).await;
    let code = "import secret, platform, os\nsecret.add_memory(text='The bike is red')\nprint(platform.system(), os.getuid())";
    let body = w
        .result(&w.bob, &call("run_python", json!({ "code": code })))
        .await;
    assert!(body.contains("Linux 1000\n[Exit code 0]"), "{body}");
    let found = w
        .result(&w.bob, &call("search_memory", json!({ "query": "bike" })))
        .await;
    assert!(found.contains("The bike is red"));
    // Ann can choose it too, and then is not asked.
    let ann = w.ann.user_id.unwrap();
    w.settings
        .set(
            &w.ann,
            &Target::user(ann),
            "execution.use_sandbox",
            Some(json!(true)),
            true,
        )
        .await
        .unwrap();
    assert!(
        w.result(&w.ann, &shell("uname"))
            .await
            .contains("Linux\n[Exit code 0]")
    );
    w.engine.forget_user(ann, &[]).await;
    w.engine.forget_user(w.bob.user_id.unwrap(), &[]).await;
    w.engine.shut_down().await;
}

#[tokio::test]
async fn a_question_pauses_the_chat_until_it_is_answered() {
    let w = World::new(&["caller"], Some(4)).await;
    let ask = call(
        "ask_user",
        json!({ "questions": [
            { "question": "Which colour?", "kind": "single", "options": ["red", "blue"] },
            { "question": "Why?", "kind": "open" },
        ] }),
    );
    // A question and an approval in one go: both must be settled.
    let run = w
        .ask(&w.ann, &format!("{ask}\n{}", shell("echo both")))
        .await;
    let approval = w.asked(&w.ann, &run).await[0].id;
    let id = w.engine.questions(&w.ann).await.unwrap()[0].id;
    w.engine.decide(&w.ann, approval, yes()).await.unwrap();
    assert_eq!(w.state(&w.ann, &run).await, "waiting");
    let answer = |choice: &str| {
        let choice = secret_tools::ask::Answer {
            choices: vec![choice.into()],
            text: None,
        };
        let text = secret_tools::ask::Answer {
            choices: vec![],
            text: Some("It is calm".into()),
        };
        Some(vec![choice, text])
    };
    let wrong = w.engine.answer_question(&w.ann, id, answer("green")).await;
    assert!(matches!(wrong, Err(CoreError::Invalid(_))));
    let other = w.engine.answer_question(&w.bob, id, answer("blue")).await;
    assert!(matches!(other, Err(CoreError::NotFound(_))));
    w.engine
        .answer_question(&w.ann, id, answer("blue"))
        .await
        .unwrap();
    let events = w.follow(&w.ann, &run).await;
    assert!(events.iter().any(|e| e.kind == "question"));
    let body = last_body(&w.detail(&w.ann, &run).await);
    assert!(
        body.contains("[\"blue\"]") && body.contains("It is calm"),
        "{body}"
    );
    assert!(body.contains("both\n[Exit code 0]"));

    let run = w.ask(&w.bob, &ask).await;
    w.reaches(&w.bob, &run, "waiting").await;
    let id = w.engine.questions(&w.bob).await.unwrap()[0].id;
    w.engine.answer_question(&w.bob, id, None).await.unwrap();
    w.follow(&w.bob, &run).await;
    assert!(last_body(&w.detail(&w.bob, &run).await).contains("chose not to answer"));
    let again = w.engine.answer_question(&w.bob, id, None).await;
    assert!(matches!(again, Err(CoreError::Decided)));
}

#[tokio::test]
async fn code_gets_secrets_that_nobody_else_sees() {
    const VALUE: &str = "tr0ub4dor-and-3";
    let w = World::new(&["caller"], Some(4)).await;
    let save = async |allow: bool, value: Option<&str>| {
        let new = NewSecret {
            name: "SITE_KEY".into(),
            value: value.map(Into::into),
            description: "for the site".into(),
            allow,
            profile_id: None,
        };
        w.engine.save_secret(&w.ann, new).await
    };
    assert!(save(false, None).await.is_err(), "there is none to keep");
    assert!(save(false, Some("short")).await.is_err());
    save(false, Some(VALUE)).await.unwrap();
    w.allow(&w.ann, "run_command").await;
    w.allow(&w.ann, "run_python").await;

    // A rule for the tool is not one for the secret.
    let check = format!(
        "[ \"$SITE_KEY\" = {} ] && echo same; echo \"<$SITE_KEY>\"",
        "tr0ub4dor-'and-3'"
    );
    let command = call(
        "run_command",
        json!({ "command": check, "secrets": ["SITE_KEY"] }),
    );
    let run = w.ask(&w.ann, &command).await;
    let asked = w.asked(&w.ann, &run).await;
    assert!(asked[0].reason.contains("SITE_KEY"), "{}", asked[0].reason);
    w.engine.decide(&w.ann, asked[0].id, yes()).await.unwrap();
    let events = w.follow(&w.ann, &run).await;
    let body = last_body(&w.detail(&w.ann, &run).await);
    assert!(body.contains("same\n<[hidden]>\n[Exit code 0]"), "{body}");
    assert!(events.iter().all(|e| !e.data.to_string().contains(VALUE)));
    for file in std::fs::read_dir(w.data.path().join("commands")).unwrap() {
        let saved = std::fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(!saved.contains(VALUE), "{saved}");
    }

    // Once it is allowed, the tool's rule decides. The value is kept.
    let stored = save(true, None).await.unwrap();
    assert!(!String::from_utf8_lossy(&stored.value).contains(VALUE));
    let code = "import os; print(len(os.environ['SITE_KEY']), os.environ['SITE_KEY'])";
    let python = call(
        "run_python",
        json!({ "code": code, "secrets": ["SITE_KEY"] }),
    );
    let body = w.result(&w.ann, &python).await;
    assert!(body.contains("15 [hidden]\n[Exit code 0]"), "{body}");

    // Nobody gets it without asking for it, or from someone else.
    let without = w.result(&w.ann, &shell("echo \"<$SITE_KEY>\"")).await;
    assert!(without.contains("<>\n[Exit code 0]"), "{without}");
    let other = w.result(&w.bob, &python).await;
    assert!(
        other.contains("There is no secret named SITE_KEY"),
        "{other}"
    );

    // A custom tool says which it needs when it is saved.
    let tool = NewCustomTool {
        name: "sign".into(),
        description: "Signs.".into(),
        parameters: json!({ "type": "object", "properties": {} }),
        code: "import os\ndef run(): return 'by ' + os.environ['SITE_KEY']".into(),
        secrets: vec!["SITE_KEY".into()],
        profile_id: None,
        by_agent: false,
    };
    w.engine.save_custom_tool(&w.ann, tool).await.unwrap();
    w.allow(&w.ann, "sign").await;
    let sign = call("sign", json!({}));
    let body = w.result(&w.ann, &sign).await;
    assert!(body.contains("by [hidden]\n[Exit code 0]"), "{body}");
    save(false, None).await.unwrap();
    let run = w.ask(&w.ann, &sign).await;
    assert_eq!(w.asked(&w.ann, &run).await.len(), 1);

    w.engine.delete_secret(&w.ann, "SITE_KEY").await.unwrap();
    assert!(w.engine.secrets(&w.ann).await.unwrap().is_empty());
    let gone = w.result(&w.ann, &python).await;
    assert!(gone.contains("There is no secret named"), "{gone}");
}
