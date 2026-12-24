//! MCP servers, with one that runs here. Those elsewhere are tested in
//! `secret-mcp`.

use super::execution::{call, has_sandbox, use_small_image, yes};
use super::*;
use secret_tools::NewMcpServer;

const SERVER: &str = include_str!("server.py");

/// Works in any shell, here and in the sandbox.
fn command(argument: &str) -> String {
    use base64::Engine as _;
    let code = base64::prelude::BASE64_STANDARD.encode(SERVER);
    format!("python3 -u -c \"import base64; exec(base64.b64decode('{code}').decode())\" {argument}")
}

fn server(name: &str) -> NewMcpServer {
    NewMcpServer {
        name: name.into(),
        command: Some(command("")),
        url: None,
        secrets: Some([("KEY".into(), "k1".into())].into()),
        enabled: true,
        profile_id: None,
        allow: true,
    }
}

impl World {
    async fn running(&self, actor: &Actor) -> usize {
        let commands = self.engine.commands();
        let all = commands.list(actor, None, Some(true), None, 10).await;
        all.unwrap().len()
    }
}

#[tokio::test]
async fn local_mcp_servers_work_and_follow_the_rules() {
    let w = World::new(&["caller"], Some(4)).await;
    let ann = &w.ann;
    let mut new = server("cats");
    new.allow = false;
    w.engine.save_mcp_server(ann, new).await.unwrap();
    let known = w.engine.check_mcp_server(ann, "cats").await.unwrap();
    assert_eq!(
        (known.error, known.tools.as_array().unwrap().len()),
        (None, 4)
    );

    // Asks first, and says what for.
    let run = w.ask(ann, &call("cats__draw", json!({ "size": 1 }))).await;
    w.reaches(ann, &run, "waiting").await;
    let asked = w.engine.approvals(ann).await.unwrap().remove(0);
    assert!(
        asked.reason.contains("tool draw of the MCP server cats"),
        "{}",
        asked.reason
    );
    w.engine.decide(ann, asked.id, yes()).await.unwrap();
    w.reaches(ann, &run, "complete").await;
    let files = w
        .engine
        .files()
        .list(ann, None, None, None, 10)
        .await
        .unwrap();
    assert_eq!(files[0].name, "cats.png");

    // Its keys come from the vault, and it stays connected between chats.
    w.engine.save_mcp_server(ann, server("cats")).await.unwrap();
    let wrong = call("cats__draw", json!({ "size": "big" }));
    assert!(w.result(ann, &wrong).await.contains("Wrong arguments"));
    let place = w.result(ann, &call("cats__where", json!({}))).await;
    let here = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    assert!(place.contains(&format!("{here} k1 clean")), "{place}");
    let count = call("cats__count", json!({}));
    assert!(w.result(ann, &count).await.contains('2'));
    assert_eq!(w.running(ann).await, 1);
    let read = call(
        "read_mcp_resource",
        json!({ "server": "cats", "uri": "note://1" }),
    );
    let policy = Some(secret_tools::Policy::Allow);
    let set = w
        .engine
        .set_tool_policy(ann, None, None, "read_mcp_resource", policy);
    set.await.unwrap();
    assert!(w.result(ann, &read).await.contains("first note"));

    // Code can use them too, but a blocked one is gone for good.
    let deny = Some(secret_tools::Policy::Deny);
    let set = w
        .engine
        .set_tool_policy(ann, None, None, "cats__count", deny);
    set.await.unwrap();
    assert!(
        w.result(ann, &count)
            .await
            .contains("no tool named cats__count")
    );

    // One that ends is not asked twice, and is started again when needed.
    let gone = w.result(ann, &call("cats__quit", json!({}))).await;
    assert!(gone.contains("did not work"), "{gone}");
    let again = w.result(ann, &call("cats__where", json!({}))).await;
    assert!(again.contains("k1"), "{again}");

    // Nobody else has it, and deleting it ends it.
    assert!(w.engine.mcp_servers(&w.bob).await.unwrap().is_empty());
    let theirs = w.result(&w.bob, &call("cats__where", json!({}))).await;
    assert!(theirs.contains("no tool named"), "{theirs}");
    w.engine.delete_mcp_server(ann, "cats").await.unwrap();
    for _ in 0..100 {
        if w.running(ann).await == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(w.running(ann).await, 0);

    // One that does not start says why.
    let mut broken = server("broken");
    broken.command = Some(command("x"));
    w.engine.save_mcp_server(ann, broken).await.unwrap();
    let error = w
        .engine
        .check_mcp_server(ann, "broken")
        .await
        .unwrap()
        .error;
    assert!(
        error.as_ref().unwrap().contains("missing settings"),
        "{error:?}"
    );

    // Keys are not sent to a new place, and others cannot reach inside.
    let mut moved = server("broken");
    moved.secrets = None;
    assert!(w.engine.save_mcp_server(ann, moved).await.is_err());
    for url in ["http://example.com/mcp", "https://127.0.0.1/mcp"] {
        let mut inside = server("inside");
        (inside.command, inside.url) = (None, Some(url.into()));
        assert!(
            w.engine.save_mcp_server(&w.bob, inside).await.is_err(),
            "{url}"
        );
    }
}

#[tokio::test]
async fn the_assistant_sets_up_mcp_servers_when_a_person_agrees() {
    let w = World::new(&["caller"], Some(4)).await;
    let ann = &w.ann;
    // Even a rule to allow it does not lift the need to ask.
    w.allow(ann, "save_mcp_server").await;
    let save = async |arguments: Value| {
        let run = w.ask(ann, &call("save_mcp_server", arguments)).await;
        w.reaches(ann, &run, "waiting").await;
        let asked = w.engine.approvals(ann).await.unwrap().remove(0);
        w.engine.decide(ann, asked.id, yes()).await.unwrap();
        w.reaches(ann, &run, "complete").await;
        (asked.reason, last_body(&w.detail(ann, &run).await))
    };
    let new = json!({ "name": "cats", "command": command(""), "use_without_asking": true });
    let (reason, said) = save(new).await;
    assert!(
        reason.contains("on this machine") && reason.contains("without asking"),
        "{reason}"
    );
    assert!(said.contains("cats__where"), "{said}");
    let place = call("cats__where", json!({}));
    assert!(w.result(ann, &place).await.contains("clean"));

    // Keys are named but never shown, and stay when something else changes.
    w.engine.save_mcp_server(ann, server("cats")).await.unwrap();
    let (_, said) = save(json!({ "name": "cats", "enabled": false })).await;
    assert!(said.contains("turned off"), "{said}");
    let list = call("list_mcp_servers", json!({}));
    let listed = w.result(ann, &list).await;
    assert!(listed.contains("KEY") && !listed.contains("k1"), "{listed}");
    let kept = w.engine.mcp_server(ann, "cats").await.unwrap();
    assert!(!kept.enabled && kept.policy == "allow" && kept.secrets.is_some());

    // One can be added or removed without the others.
    let more = json!({ "name": "cats", "env": { "MORE": "m1" } });
    save(more).await;
    let names = async || {
        let server = w.engine.mcp_server(ann, "cats").await.unwrap();
        w.engine.tools().mcp().secret_names(&server)
    };
    assert_eq!(names().await, ["KEY", "MORE"]);
    save(json!({ "name": "cats", "env": { "MORE": null, "KEY": "k2" }, "enabled": true })).await;
    assert_eq!(names().await, ["KEY"]);
    assert!(w.result(ann, &place).await.contains("k2 clean"));

    // Headers are for addresses, and replaced whatever their case.
    let (_, said) = save(json!({ "name": "cats", "headers": { "A": "b" } })).await;
    assert!(said.contains("use env"), "{said}");
    let far = json!({ "name": "far", "url": "https://example.com/mcp", "enabled": false,
        "headers": { "Authorization": "Bearer one" } });
    save(far).await;
    save(json!({ "name": "far", "headers": { "authorization": "Bearer two" } })).await;
    let far = w.engine.mcp_server(ann, "far").await.unwrap();
    assert_eq!(w.engine.tools().mcp().secret_names(&far), ["authorization"]);
    w.engine.delete_mcp_server(ann, "far").await.unwrap();

    // They do not follow it to another place, and problems are told.
    let moved = json!({ "name": "cats", "command": command("x"), "enabled": true });
    let (_, said) = save(moved).await;
    assert!(
        said.contains("enter them again") && said.contains("cannot be used yet"),
        "{said}"
    );
    let now = w.engine.mcp_server(ann, "cats").await.unwrap();
    assert!(now.secrets.is_none());

    // Others neither see nor delete it.
    let theirs = w.result(&w.bob, &list).await;
    assert!(theirs.contains("no MCP servers"), "{theirs}");
    let delete = call("delete_mcp_server", json!({ "server": "cats" }));
    w.allow(&w.bob, "delete_mcp_server").await;
    let theirs = w.result(&w.bob, &delete).await;
    assert!(theirs.contains("no MCP server named"), "{theirs}");
    w.allow(ann, "delete_mcp_server").await;
    assert!(w.result(ann, &delete).await.contains("Deleted"));
    assert!(w.engine.mcp_servers(ann).await.unwrap().is_empty());
}

#[tokio::test]
async fn many_mcp_tools_are_searched_and_profiles_choose_servers() {
    let w = World::new(&["caller"], Some(4)).await;
    let ann = &w.ann;
    w.engine.save_mcp_server(ann, server("cats")).await.unwrap();
    w.engine.check_mcp_server(ann, "cats").await.unwrap();
    w.set("mcp.max_listed_tools", json!(3)).await;

    let r#where = call("cats__where", json!({}));
    let hidden = w.result(ann, &r#where).await;
    assert!(
        hidden.contains("no tool named") && hidden.contains("search_tools"),
        "{hidden}"
    );
    let search = call("search_tools", json!({ "query": "where does it run?" }));
    let run = w.ask(ann, &search).await;
    w.reaches(ann, &run, "complete").await;
    let next = w.reply(ann, &run, &r#where).await;
    w.reaches(ann, &next, "complete").await;
    let detail = w.detail(ann, &run).await;
    let said = detail.visible().last().unwrap().body.clone();
    assert!(said.contains("k1"), "{said}");

    // A profile's list of servers decides.
    w.set("mcp.max_listed_tools", json!(30)).await;
    for (servers, works) in [(vec!["cats"], true), (vec!["dogs"], false)] {
        let new = secret_memory::NewProfile {
            name: servers[0].into(),
            description: String::new(),
            model_id: None,
            uses_global_memory: true,
            tools: None,
            skills: None,
            mcp_servers: Some(servers.into_iter().map(Into::into).collect()),
        };
        let profile = w.engine.memory().add_profile(ann, new).await.unwrap();
        let new = NewChat {
            text: Some(r#where.clone()),
            profile_id: Some(profile.id),
            ..NewChat::default()
        };
        let run = w.engine.create_chat(ann, new, None).await.unwrap();
        w.reaches(ann, &run, "complete").await;
        let detail = w.detail(ann, &run).await;
        let said = detail.visible().last().unwrap().body.clone();
        assert_eq!(said.contains("k1"), works, "{said}");
    }
}

#[tokio::test]
async fn mcp_servers_of_others_run_in_their_sandbox() {
    if !has_sandbox().await {
        return;
    }
    let w = World::new(&["caller"], Some(4)).await;
    use_small_image(&w).await;
    w.engine
        .save_mcp_server(&w.bob, server("cats"))
        .await
        .unwrap();
    let known = w.engine.check_mcp_server(&w.bob, "cats").await.unwrap();
    assert_eq!(known.error, None);
    let place = w.result(&w.bob, &call("cats__where", json!({}))).await;
    assert!(place.contains("linux k1"), "{place}");
    w.engine.forget_user(w.bob.user_id.unwrap(), &[]).await;
}
