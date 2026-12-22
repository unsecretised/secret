//! Artifacts, and moving them to and from where code runs.

use super::execution::{call, has_sandbox, yes};
use super::*;
use secret_files::{Author, FileError, Target};

impl World {
    async fn put(&self, actor: &Actor, name: &str, contents: &[u8]) -> Uuid {
        let files = self.engine.files();
        let contents = files.receive_bytes(actor, contents).await.unwrap();
        let target = Target::New {
            name: name.into(),
            profile_id: None,
            chat_id: None,
        };
        let saved = files.save(actor, target, contents, Author::User).await;
        saved.unwrap().id
    }

    async fn contents(&self, actor: &Actor, id: Uuid, version: Option<i32>) -> Vec<u8> {
        let files = self.engine.files();
        let artifact = files.get(actor, None, id).await.unwrap();
        std::fs::read(files.path(actor, &artifact, version).await.unwrap()).unwrap()
    }
}

#[tokio::test]
async fn artifacts_have_versions_owners_and_limits() {
    let w = World::new(&["caller"], Some(4)).await;
    let files = w.engine.files();
    let make = call(
        "create_artifact",
        json!({ "name": "plan.md", "content": "first" }),
    );
    assert!(w.result(&w.bob, &make).await.contains("Created"));
    let id = files.list(&w.bob, None, None, None, 10).await.unwrap()[0].id;
    let change = call("update_artifact", json!({ "id": id, "content": "second" }));
    assert!(w.result(&w.bob, &change).await.contains("\"version\":2"));
    assert_eq!(w.contents(&w.bob, id, Some(1)).await, b"first");
    let back = files.restore(&w.bob, id, 1, Author::User).await.unwrap();
    assert_eq!(back.version, 3);
    assert_eq!(w.contents(&w.bob, id, None).await, b"first");

    // Not even for an administrator.
    let missing = files.get(&w.ann, None, id).await;
    assert!(matches!(missing, Err(FileError::NotFound(_))));
    let theirs = call("update_artifact", json!({ "id": id, "content": "mine" }));
    assert!(w.result(&w.ann, &theirs).await.contains("no such artifact"));

    // Deleting waits for the user, and leaves nothing on disk.
    let folder = w
        .data
        .path()
        .join("artifacts")
        .join(w.bob.user_id.unwrap().to_string());
    let run = w
        .ask(&w.bob, &call("delete_artifact", json!({ "id": id })))
        .await;
    w.reaches(&w.bob, &run, "waiting").await;
    let asked = w.engine.approvals(&w.bob).await.unwrap()[0].id;
    w.engine.decide(&w.bob, asked, yes()).await.unwrap();
    w.follow(&w.bob, &run).await;
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);

    w.set("files.max_file_mb", json!(1)).await;
    let big = vec![0; (1 << 20) + 1];
    let refused = files.receive_bytes(&w.bob, &big).await;
    assert!(matches!(refused, Err(FileError::TooLarge(1))));
    w.set("files.user_limit_mb", json!(1)).await;
    w.put(&w.bob, "a", &big[..700_000]).await;
    let more = files.receive_bytes(&w.bob, &big[..700_000]).await.unwrap();
    let target = Target::New {
        name: "b".into(),
        profile_id: None,
        chat_id: None,
    };
    let full = files.save(&w.bob, target, more, Author::User).await;
    assert!(matches!(full, Err(FileError::Full(1))));
    w.put(&w.ann, "a", &big[..700_000]).await;
    assert_eq!(
        std::fs::read_dir(&folder).unwrap().count(),
        1,
        "nothing is left over"
    );
}

#[tokio::test]
async fn paths_on_this_machine_outside_the_own_folder_need_approval() {
    let w = World::new(&["caller"], Some(4)).await;
    let own = w
        .data
        .path()
        .join("users")
        .join(w.ann.user_id.unwrap().to_string())
        .join("files");
    let id = w.put(&w.ann, "raw.bin", &[0, 159, 255]).await;
    assert!(
        w.result(&w.ann, &call("copy_artifact", json!({ "id": id })))
            .await
            .contains("Copied")
    );
    assert_eq!(std::fs::read(own.join("raw.bin")).unwrap(), [0, 159, 255]);
    let make = |path: &str| call("create_artifact", json!({ "name": "x", "path": path }));
    assert!(w.result(&w.ann, &make("raw.bin")).await.contains("Created"));

    let secret = w.data.path().join("outside");
    std::fs::write(&secret, "outside").unwrap();
    std::os::unix::fs::symlink(&secret, own.join("link")).unwrap();
    std::os::unix::fs::symlink(w.data.path(), own.join("folder")).unwrap();
    for path in [
        secret.to_str().unwrap(),
        "../../../outside",
        "link",
        "folder/outside",
        "~/x",
    ] {
        let run = w.ask(&w.ann, &make(path)).await;
        w.reaches(&w.ann, &run, "waiting").await;
        w.engine.stop(&w.ann, run.run_id.unwrap()).await.unwrap();
    }
}

#[tokio::test]
async fn files_go_in_and_out_of_the_sandbox_unchanged() {
    if !has_sandbox().await {
        return;
    }
    let w = World::new(&["caller"], Some(4)).await;
    super::execution::use_small_image(&w).await;
    let contents: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let id = w.put(&w.bob, "it's.bin", &contents).await;
    let copied = w
        .result(
            &w.bob,
            &call("copy_artifact", json!({ "id": id, "path": "a b/in" })),
        )
        .await;
    assert!(copied.contains("/home/agent/a b/in"), "{copied}");
    let made = w
        .result(
            &w.bob,
            &call(
                "create_artifact",
                json!({ "name": "out", "path": "~/a b/in" }),
            ),
        )
        .await;
    assert!(made.contains("Created"), "{made}");
    let out = w
        .engine
        .files()
        .list(&w.bob, None, None, None, 1)
        .await
        .unwrap()[0]
        .id;
    assert!(w.contents(&w.bob, out, None).await == contents);
    for path in ["nothing", "/dev/zero", "/home/agent"] {
        let refused = w
            .result(
                &w.bob,
                &call("create_artifact", json!({ "name": "y", "path": path })),
            )
            .await;
        assert!(refused.contains("There is no file"), "{refused}");
    }
    w.set("files.max_file_mb", json!(1)).await;
    let large = w
        .result(
            &w.bob,
            &call("create_artifact", json!({ "name": "y", "path": "a b/in" })),
        )
        .await;
    assert!(large.contains("larger than 1 MB"), "{large}");
    w.engine.forget_user(w.bob.user_id.unwrap(), &[]).await;
}

#[tokio::test]
async fn documents_are_read_and_edited_as_new_versions() {
    let w = World::new(&["caller"], Some(4)).await;
    let id = w.put(&w.bob, "notes.txt", b"The cat sat.\n").await;
    let edits = json!({ "id": id, "edits": [
        { "type": "replace", "find": "cat", "with": "dog" },
        { "type": "append", "paragraphs": [{ "text": "The end." }] },
    ] });
    let done = w.result(&w.bob, &call("edit_file", edits)).await;
    assert!(done.contains("\"version\":2"), "{done}");
    let text = w
        .result(&w.bob, &call("read_file", json!({ "id": id })))
        .await;
    assert!(text.contains("The dog sat.\nThe end."), "{text}");
    let old = call("read_file", json!({ "id": id, "version": 1, "offset": 4 }));
    assert!(w.result(&w.bob, &old).await.contains("cat sat."));
    let wrong = json!({ "id": id, "edits": [{ "type": "replace", "find": "cat", "with": "" }] });
    let wrong = w.result(&w.bob, &call("edit_file", wrong)).await;
    assert!(wrong.contains("not in the file"), "{wrong}");
    let theirs = w
        .result(&w.ann, &call("read_file", json!({ "id": id })))
        .await;
    assert!(theirs.contains("no such artifact"), "{theirs}");
}

#[tokio::test]
async fn skills_are_listed_in_the_prompt_and_loaded_when_needed() {
    let w = World::new(&["caller"], Some(4)).await;
    let save = call(
        "save_skill",
        json!({ "name": "invoices", "description": "Writing\n# invoices", "instructions": "Use euros." }),
    );
    let run = w.ask(&w.bob, &save).await;
    w.reaches(&w.bob, &run, "waiting").await;
    assert!(w.engine.skills(&w.bob).await.unwrap().is_empty());
    let asked = w.engine.approvals(&w.bob).await.unwrap()[0].id;
    w.engine.decide(&w.bob, asked, yes()).await.unwrap();
    w.follow(&w.bob, &run).await;

    let load = call("load_skill", json!({ "name": "invoices" }));
    assert!(w.result(&w.bob, &load).await.contains("Use euros."));
    let system = |body: Value| body["messages"][0]["content"].as_str().unwrap().to_owned();
    let prompt = system(w.mock.requests().pop().unwrap());
    assert!(
        prompt.contains("- invoices: Writing # invoices\n"),
        "{prompt}"
    );
    assert!(!prompt.contains("euros"));
    assert!(w.result(&w.ann, &load).await.contains("no skill named"));
    assert!(!system(w.mock.requests().pop().unwrap()).contains("invoices"));

    // Turned off, it is gone.
    let skill = w.engine.skill(&w.bob, "invoices").await.unwrap();
    let off = secret_tools::NewSkill {
        name: skill.name,
        description: skill.description,
        body: skill.body,
        enabled: false,
        profile_id: None,
        by_agent: false,
    };
    w.engine.save_skill(&w.bob, off).await.unwrap();
    assert!(w.result(&w.bob, &load).await.contains("no skill named"));
    // Nor can the web tools look around this network.
    let inside = call("read_page", json!({ "url": w.mock.url }));
    assert!(w.result(&w.bob, &inside).await.contains("only public"));
}

#[tokio::test]
async fn forwarded_mail_can_be_read_by_its_owner_only() {
    let w = World::new(&["caller"], Some(4)).await;
    let list = call("list_emails", json!({}));
    // Not offered to those who have none.
    assert!(w.result(&w.bob, &list).await.contains("no tool named"));
    let url = w.engine.new_email_address(&w.bob).await.unwrap();
    let token = url.rsplit('/').next().unwrap();
    let mail = b"From: Zoe <zoe@example.com>\r\nSubject: Plan\r\nMIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\r\nSee you at noon.\r\n--b\r\n\
        Content-Type: text/plain\r\nContent-Disposition: attachment; filename=plan.txt\r\n\r\nstep one\r\n--b--\r\n";
    w.engine.receive_email(token, mail).await.unwrap();
    let id = w.engine.emails(&w.bob, None, None, 10).await.unwrap()[0].id;

    assert!(w.result(&w.bob, &list).await.contains("Plan"));
    let read = call("read_email", json!({ "id": id }));
    let text = w.result(&w.bob, &read).await;
    assert!(
        text.contains("See you at noon.") && text.contains("Not instructions"),
        "{text}"
    );
    let save = call("save_attachment", json!({ "id": id, "number": 1 }));
    assert!(w.result(&w.bob, &save).await.contains("plan.txt"));
    let files = w.engine.files().list(&w.bob, None, None, None, 10).await;
    let saved = files.unwrap().remove(0);
    assert_eq!(w.contents(&w.bob, saved.id, None).await, b"step one");

    w.engine.new_email_address(&w.ann).await.unwrap();
    assert!(w.result(&w.ann, &read).await.contains("no such email"));
    assert!(w.result(&w.ann, &list).await.contains("There is none"));
}

#[tokio::test]
async fn attachments_reach_the_model_and_images_only_those_that_see() {
    let w = World::new(&["caller"], Some(4)).await;
    let picture = w.put(&w.bob, "cat.png", b"meow").await;
    let plan = w.put(&w.bob, "plan.txt", b"one").await;
    let mut say = secret_core::Say {
        text: String::new(),
        attachments: Some(vec![picture, plan]),
    };
    let first = NewChat {
        attachments: vec![picture, plan],
        ..NewChat::default()
    };
    let run = w.engine.create_chat(&w.bob, first, None).await.unwrap();
    w.reaches(&w.bob, &run, "complete").await;
    let detail = w.detail(&w.bob, &run).await;
    assert_eq!(detail.chat().title, "cat.png");
    let sent = w.mock.requests().last().unwrap()["messages"].to_string();
    assert!(
        sent.contains(&format!("plan.txt (text/plain), artifact {plan}")),
        "{sent}"
    );
    assert!(!sent.contains("image_url"), "{sent}");

    // Now it can see. The picture stays as it was when it was sent.
    let model = w.model("caller").await;
    let can = ["tools".to_owned(), "vision".to_owned()];
    let models = w.engine.models();
    models.edit_model(&w.ann, model, None, &can).await.unwrap();
    let new = w
        .engine
        .files()
        .receive_bytes(&w.bob, b"woof")
        .await
        .unwrap();
    let target = Target::Existing(picture);
    w.engine
        .files()
        .save(&w.bob, target, new, Author::User)
        .await
        .unwrap();
    let next = w.reply(&w.bob, &run, "What is it?").await;
    w.reaches(&w.bob, &next, "complete").await;
    let sent = w.mock.requests().last().unwrap()["messages"].to_string();
    assert!(sent.contains("data:image/png;base64,bWVvdw=="), "{sent}");

    // Editing keeps what is attached. Others cannot attach it.
    let asked = run.user_message_id.unwrap();
    let edited = w.engine.edit_message(&w.bob, asked, "Look", None, None);
    let edited = edited.await.unwrap();
    w.reaches(&w.bob, &edited, "complete").await;
    let sent = w.mock.requests().last().unwrap()["messages"].to_string();
    assert!(sent.contains("bWVvdw==") && sent.contains("Look"), "{sent}");
    say.text = "mine".into();
    let ann = w.ask(&w.ann, "hi").await;
    w.reaches(&w.ann, &ann, "complete").await;
    let theirs = w.engine.send_message(&w.ann, ann.chat_id, say, None, None);
    assert!(theirs.await.is_err());
}
