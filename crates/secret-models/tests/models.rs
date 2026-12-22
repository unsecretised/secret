use std::sync::Arc;

use secret_db::testing::TestDb;
use secret_models::testing::{KEY, MODELS, MockServer};
use secret_models::*;
use secret_settings::{Registry, SettingsService};
use secret_types::Actor;
use secret_vault::Vault;
use serde_json::json;
use uuid::Uuid;

fn service(db: &TestDb) -> ModelService {
    let settings = SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()));
    ModelService::new(db.app.clone(), settings, Vault::from_key(&[7; 32]))
}

fn endpoint(name: &str, url: &str) -> NewEndpoint {
    NewEndpoint {
        name: name.into(),
        base_url: url.into(),
        api_key: Some(KEY.into()),
        shared: false,
        is_local: false,
        max_concurrent: 4,
    }
}

async fn model(s: &ModelService, actor: &Actor, name: &str) -> Uuid {
    let all = s.models(actor).await.unwrap();
    all.iter().find(|m| m.name == name).unwrap().id
}

/// Everything a model says: thinking, text, tokens, and how it ended.
async fn ask(
    s: &ModelService,
    actor: &Actor,
    name: &str,
) -> (String, String, Usage, Result<(), ModelError>) {
    let target = s.target(actor, model(s, actor, name).await).await.unwrap();
    let messages = [ChatMessage::new("user", "hi")];
    let mut stream = s.chat(&target, &messages, &[]).await.unwrap();
    let (mut thinking, mut text, mut usage) = (String::new(), String::new(), Usage::default());
    loop {
        match stream.next().await {
            Ok(Some(Delta::Thinking(t))) => thinking += &t,
            Ok(Some(Delta::Text(t))) => text += &t,
            Ok(Some(Delta::Usage(u))) => usage = u,
            Ok(Some(Delta::Call(_))) => unreachable!("no tools were offered"),
            Ok(None) => return (thinking, text, usage, Ok(())),
            Err(e) => return (thinking, text, usage, Err(e)),
        }
    }
}

#[tokio::test]
async fn servers_that_stream_differently_look_the_same() {
    let (db, mock) = (TestDb::new().await, MockServer::start().await);
    let s = service(&db);
    let admin = Actor::admin(db.add_user("admin").await);
    let e = s
        .add_endpoint(&admin, endpoint("mock", &mock.url))
        .await
        .unwrap();
    assert_eq!(
        s.test_endpoint(&admin, e.id).await.unwrap().models,
        MODELS.len()
    );

    let (thinking, text, usage, end) = ask(&s, &admin, "echo").await;
    assert_eq!(
        (thinking.as_str(), text.as_str()),
        ("Let me think.", "You said: hi")
    );
    assert_eq!(
        usage,
        Usage {
            prompt_tokens: Some(7),
            completion_tokens: Some(5)
        }
    );
    end.unwrap();
    let (thinking, text, ..) = ask(&s, &admin, "tagged").await;
    assert_eq!((thinking.as_str(), text.as_str()), ("hmm", "Hello"));
    let (_, text, _, end) = ask(&s, &admin, "cut").await;
    assert_eq!(text, "partial");
    assert!(
        matches!(end, Err(ModelError::Truncated | ModelError::Connect(_))),
        "{end:?}"
    );

    let broken = s
        .target(&admin, model(&s, &admin, "broken").await)
        .await
        .unwrap();
    let error = s.chat(&broken, &[], &[]).await.err().unwrap().to_string();
    assert!(
        error.contains("500") && error.contains("out of memory"),
        "{error}"
    );
}

#[tokio::test]
async fn keys_are_encrypted_and_not_sent_to_a_new_address() {
    let (db, mock) = (TestDb::new().await, MockServer::start().await);
    let s = service(&db);
    let admin = Actor::admin(db.add_user("admin").await);
    let e = s
        .add_endpoint(&admin, endpoint("mock", &mock.url))
        .await
        .unwrap();
    let stored = e.api_key.unwrap();
    assert!(!stored.windows(KEY.len()).any(|w| w == KEY.as_bytes()));

    let to = |url: &str, api_key| EndpointChanges {
        base_url: Some(url.into()),
        api_key,
        ..Default::default()
    };
    let moved = s
        .change_endpoint(&admin, e.id, to("http://127.0.0.1:1/v1", None))
        .await;
    assert!(matches!(moved, Err(ModelServiceError::KeyNeeded)));
    // The same server under another path is fine.
    s.change_endpoint(&admin, e.id, to(&format!("{}/", mock.url), None))
        .await
        .unwrap();
    s.test_endpoint(&admin, e.id).await.unwrap();
    let removed = EndpointChanges {
        api_key: Some(None),
        ..Default::default()
    };
    s.change_endpoint(&admin, e.id, removed).await.unwrap();
    let result = s.test_endpoint(&admin, e.id).await;
    assert!(matches!(
        result,
        Err(ModelServiceError::Model(ModelError::Unauthorized))
    ));
}

#[tokio::test]
async fn ordinary_users_cannot_reach_private_addresses() {
    let (db, mock) = (TestDb::new().await, MockServer::start().await);
    let s = service(&db);
    let bob = Actor::user(db.add_user("bob").await);
    for url in [
        mock.url.as_str(),
        "http://api.example.com/v1",
        "https://127.0.0.1/v1",
        "https://u:p@example.com",
        "nonsense",
    ] {
        let result = s.add_endpoint(&bob, endpoint("x", url)).await;
        assert!(
            matches!(result, Err(ModelServiceError::Invalid(_))),
            "{url}"
        );
    }
    let local = NewEndpoint {
        is_local: true,
        ..endpoint("x", "https://api.example.com/v1")
    };
    assert!(matches!(
        s.add_endpoint(&bob, local).await,
        Err(ModelServiceError::NotPermitted(_))
    ));
    let shared = NewEndpoint {
        shared: true,
        ..endpoint("x", "https://api.example.com/v1")
    };
    assert!(matches!(
        s.add_endpoint(&bob, shared).await,
        Err(ModelServiceError::NotPermitted(_))
    ));

    // A name that leads to this machine is caught when it is resolved.
    let port = mock.url.trim_end_matches("/v1").rsplit(':').next().unwrap();
    let e = s
        .add_endpoint(&bob, endpoint("x", &format!("https://localhost:{port}/v1")))
        .await
        .unwrap();
    let error = s.test_endpoint(&bob, e.id).await.err().unwrap().to_string();
    assert!(error.contains("public address"), "{error}");
}

#[tokio::test]
async fn shared_endpoints_are_usable_by_all_and_private_ones_are_not() {
    let (db, mock) = (TestDb::new().await, MockServer::start().await);
    let s = service(&db);
    let admin = Actor::admin(db.add_user("admin").await);
    let bob = Actor::user(db.add_user("bob").await);
    let shared = NewEndpoint {
        shared: true,
        ..endpoint("house", &mock.url)
    };
    let shared = s.add_endpoint(&admin, shared).await.unwrap();
    s.test_endpoint(&admin, shared.id).await.unwrap();
    let echo = model(&s, &bob, "echo").await;
    assert!(matches!(
        s.candidates(&bob, Role::Chat, None).await,
        Err(ModelServiceError::NoModel(_))
    ));
    s.set_role(&admin, Role::Chat, &[echo], true).await.unwrap();
    assert_eq!(s.candidates(&bob, Role::Chat, None).await.unwrap(), [echo]);
    assert_eq!(ask(&s, &bob, "echo").await.1, "You said: hi");

    // Using it is not managing it.
    for result in [
        s.test_endpoint(&bob, shared.id).await.err(),
        s.delete_endpoint(&bob, shared.id).await.err(),
        s.edit_model(&bob, echo, None, &[]).await.err(),
        s.set_role(&bob, Role::Chat, &[], true).await.err(),
    ] {
        assert!(
            matches!(result, Some(ModelServiceError::NotPermitted(_))),
            "{result:?}"
        );
    }

    let private = s
        .add_endpoint(&admin, endpoint("mine", &mock.url))
        .await
        .unwrap();
    s.test_endpoint(&admin, private.id).await.unwrap();
    assert!(matches!(
        s.endpoint(&bob, private.id).await,
        Err(ModelServiceError::NotFound(_))
    ));
    let all = s.models(&admin).await.unwrap();
    let hidden = all
        .iter()
        .find(|m| m.endpoint_id == private.id && m.name == "echo")
        .unwrap()
        .id;
    assert!(matches!(
        s.set_role(&bob, Role::Chat, &[hidden], false).await,
        Err(ModelServiceError::NotFound(_))
    ));
    assert!(matches!(
        s.set_role(&admin, Role::Chat, &[hidden], true).await,
        Err(ModelServiceError::Invalid(_))
    ));
    // Asking for a model you cannot see falls back to one you can.
    assert_eq!(
        s.candidates(&bob, Role::Chat, Some(hidden)).await.unwrap(),
        [echo]
    );

    // Your own choice replaces the shared one.
    let tagged = model(&s, &bob, "tagged").await;
    s.set_role(&bob, Role::Chat, &[tagged], false)
        .await
        .unwrap();
    assert_eq!(
        s.candidates(&bob, Role::Chat, None).await.unwrap(),
        [tagged]
    );
    assert_eq!(
        s.candidates(&bob, Role::Chat, Some(echo)).await.unwrap(),
        [echo, tagged]
    );
}

#[tokio::test]
async fn corrections_survive_rediscovery() {
    let (db, mock) = (TestDb::new().await, MockServer::start().await);
    let s = service(&db);
    let admin = Actor::admin(db.add_user("admin").await);
    let e = s
        .add_endpoint(&admin, endpoint("mock", &mock.url))
        .await
        .unwrap();
    s.test_endpoint(&admin, e.id).await.unwrap();
    let small = s
        .model(&admin, model(&s, &admin, "small").await)
        .await
        .unwrap();
    assert_eq!(small.context_length, Some(3000));
    let embed = s
        .model(&admin, model(&s, &admin, "text-embed").await)
        .await
        .unwrap();
    assert_eq!(embed.capabilities, ["embeddings"]);

    let vision = ["vision".to_owned()];
    s.edit_model(&admin, small.id, Some(9000), &vision)
        .await
        .unwrap();
    assert!(
        s.edit_model(&admin, small.id, None, &["flying".into()])
            .await
            .is_err()
    );
    s.test_endpoint(&admin, e.id).await.unwrap();
    let small = s.model(&admin, small.id).await.unwrap();
    assert_eq!(
        (small.context_length, small.capabilities),
        (Some(9000), vision.to_vec())
    );
}

#[tokio::test]
async fn tools_work_with_and_without_native_support() {
    let (db, mock) = (TestDb::new().await, MockServer::start().await);
    let s = service(&db);
    let admin = Actor::admin(db.add_user("admin").await);
    let e = s
        .add_endpoint(&admin, endpoint("mock", &mock.url))
        .await
        .unwrap();
    s.test_endpoint(&admin, e.id).await.unwrap();
    let tools = [ToolSpec {
        name: "add".into(),
        description: "Adds.".into(),
        parameters: json!({ "type": "object" }),
    }];
    let messages = [ChatMessage::new(
        "user",
        "call add {\"a\":1}\ncall add {\"a\":2}",
    )];
    for name in ["caller", "caller-text"] {
        let target = s
            .target(&admin, model(&s, &admin, name).await)
            .await
            .unwrap();
        assert!(target.native_tools, "assumed until the server objects");
        let mut stream = s.chat(&target, &messages, &tools).await.unwrap();
        let mut calls = Vec::new();
        while let Some(delta) = stream.next().await.unwrap() {
            match delta {
                Delta::Call(call) => calls.push(call),
                Delta::Text(text) => assert!(!text.contains("tool_call"), "{text}"),
                _ => {}
            }
        }
        let shown: Vec<_> = calls
            .iter()
            .map(|c| (c.name.as_str(), c.arguments.as_str()))
            .collect();
        assert_eq!(
            shown,
            [("add", "{\"a\":1}"), ("add", "{\"a\":2}")],
            "{name}"
        );
        assert_ne!(calls[0].id, calls[1].id);
    }
}

#[tokio::test]
async fn embeddings_and_rankings_are_matched_to_their_texts() {
    let (db, mock) = (TestDb::new().await, MockServer::start().await);
    let s = service(&db);
    let admin = Actor::admin(db.add_user("admin").await);
    let e = s
        .add_endpoint(&admin, endpoint("mock", &mock.url))
        .await
        .unwrap();
    s.test_endpoint(&admin, e.id).await.unwrap();
    let limit = std::time::Duration::from_secs(5);
    let embed = s
        .target(&admin, model(&s, &admin, "text-embed").await)
        .await
        .unwrap();
    // The server answers in reverse order.
    let vectors = s
        .embed(&embed, &["cat", "engine", "feline"], limit)
        .await
        .unwrap();
    assert_eq!(vectors[0], vectors[2]);
    assert_ne!(vectors[0], vectors[1]);
    let rerank = s
        .target(&admin, model(&s, &admin, "rerank").await)
        .await
        .unwrap();
    let order = s
        .rerank(&rerank, "q", &["a", "b TOP", "c"], limit)
        .await
        .unwrap();
    assert_eq!(order[0], 1);
}
