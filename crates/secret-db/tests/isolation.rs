//! Row-level security must hold even if application code forgets a filter.

use secret_db::settings::{self, Target};
use secret_db::testing::TestDb;
use secret_db::{
    audit, auth, begin, begin_auth, bootstrap, memories, migrate, pending_migrations, profiles,
    server_info, users,
};
use secret_types::{Actor, PermissionSet};
use serde_json::json;
use sqlx::Connection;
use time::OffsetDateTime;
use uuid::Uuid;

#[tokio::test]
async fn app_role_cannot_bypass_row_level_security() {
    let db = TestDb::new().await;
    let info = server_info(&db.app).await.unwrap();
    assert_eq!(info.role, "secret_app");
    assert!(!info.bypasses_rls);
}

#[tokio::test]
async fn migrations_are_tracked_and_repeatable() {
    let db = TestDb::unmigrated().await;
    assert!(pending_migrations(&db.app).await.unwrap() > 0);
    migrate(&db.owner_url).await.unwrap();
    migrate(&db.owner_url).await.unwrap();
    assert_eq!(pending_migrations(&db.app).await.unwrap(), 0);
}

#[tokio::test]
async fn users_cannot_read_or_write_each_others_settings() {
    let db = TestDb::new().await;
    let (alice, bob) = (db.add_user("alice").await, db.add_user("bob").await);
    let value = json!(1);

    let mut tx = begin(&db.app, &Actor::user(alice)).await.unwrap();
    let target = Target::user(alice);
    settings::write(&mut tx, "k", &target, None, Some(&value), Some(alice), None)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // Neither another user nor an admin sees Alice's private rows.
    for other in [Actor::user(bob), Actor::admin(bob), Actor::SERVER] {
        let mut tx = begin(&db.app, &other).await.unwrap();
        assert_eq!(settings::get(&mut tx, "k", &target).await.unwrap(), None);
        assert!(
            settings::changes(&mut tx, None, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let write = settings::write(&mut tx, "k", &target, None, Some(&json!(2)), None, None).await;
        assert!(write.is_err(), "{other:?} wrote Alice's setting");
    }

    let mut tx = begin(&db.app, &Actor::user(alice)).await.unwrap();
    assert_eq!(
        settings::get(&mut tx, "k", &target).await.unwrap(),
        Some(value)
    );
}

#[tokio::test]
async fn only_admins_write_system_settings() {
    let db = TestDb::new().await;
    let id = db.add_user("alice").await;
    let value = json!(1);
    for (actor, allowed) in [(Actor::user(id), false), (Actor::admin(id), true)] {
        let mut tx = begin(&db.app, &actor).await.unwrap();
        let result = settings::write(
            &mut tx,
            "k",
            &Target::SYSTEM,
            None,
            Some(&value),
            Some(id),
            None,
        )
        .await;
        assert_eq!(result.is_ok(), allowed);
    }
}

#[tokio::test]
async fn identity_does_not_leak_between_pooled_transactions() {
    let db = TestDb::new().await;
    let id = db.add_user("alice").await;
    for _ in 0..20 {
        begin(&db.app, &Actor::admin(id))
            .await
            .unwrap()
            .commit()
            .await
            .unwrap();
        let mut conn = db.app.acquire().await.unwrap();
        let write = settings::write(
            &mut conn,
            "k",
            &Target::SYSTEM,
            None,
            Some(&json!(1)),
            None,
            None,
        )
        .await;
        assert!(write.is_err());
    }
}

#[tokio::test]
async fn audit_log_is_append_only_and_cannot_be_forged() {
    let db = TestDb::new().await;
    let (alice, bob) = (db.add_user("alice").await, db.add_user("bob").await);
    let mut tx = begin(&db.app, &Actor::admin(alice)).await.unwrap();
    audit::record(&mut tx, &Actor::admin(alice), "test", "t", json!({}))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    for sql in ["UPDATE audit_log SET action = 'x'", "DELETE FROM audit_log"] {
        let mut tx = begin(&db.app, &Actor::admin(alice)).await.unwrap();
        assert!(sqlx::query(sql).execute(&mut *tx).await.is_err(), "{sql}");
    }
    let mut tx = begin(&db.app, &Actor::admin(alice)).await.unwrap();
    let forged = audit::record(&mut tx, &Actor::user(bob), "test", "t", json!({})).await;
    assert!(forged.is_err());
}

#[tokio::test]
async fn database_names_are_validated() {
    for name in ["", "a; DROP DATABASE x", "Upper", "a-b", "a\"b"] {
        assert!(
            bootstrap::init("postgres://unused.invalid/x", name)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn sign_in_records_are_private_even_from_admins() {
    let db = TestDb::new().await;
    let (alice, bob) = (db.add_user("alice").await, db.add_user("bob").await);
    let mut tx = begin(&db.app, &Actor::user(alice)).await.unwrap();
    auth::insert_session(&mut tx, alice, b"s", "")
        .await
        .unwrap();
    auth::insert_api_token(&mut tx, alice, "t", b"t", PermissionSet::EMPTY, None)
        .await
        .unwrap();
    auth::insert_passkey(&mut tx, alice, "p", "d", b"p", &json!({}))
        .await
        .unwrap();
    auth::add_recovery_code(&mut tx, alice, b"r").await.unwrap();
    tx.commit().await.unwrap();

    let visible = async |mut tx: secret_db::Transaction<'static, secret_db::Postgres>| {
        let mut total = 0i64;
        for sql in [
            "SELECT count(*) FROM sessions",
            "SELECT count(*) FROM api_tokens",
            "SELECT count(*) FROM passkeys",
            "SELECT count(*) FROM recovery_codes",
        ] {
            total += sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        }
        total
    };
    assert_eq!(
        visible(begin(&db.app, &Actor::user(alice)).await.unwrap()).await,
        4
    );
    for other in [Actor::admin(bob), Actor::SERVER, Actor::CONSOLE] {
        assert_eq!(visible(begin(&db.app, &other).await.unwrap()).await, 0);
    }
    assert_eq!(
        visible(begin_auth(&db.app, &Actor::SERVER).await.unwrap()).await,
        4
    );

    // Deleting the account removes all of it.
    let mut tx = begin(&db.app, &Actor::CONSOLE).await.unwrap();
    users::delete(&mut tx, alice).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        visible(begin_auth(&db.app, &Actor::SERVER).await.unwrap()).await,
        0
    );
}

/// Every table with personal data, including ones added later.
#[tokio::test]
async fn memory_and_profiles_are_private_in_every_table() {
    let db = TestDb::new().await;
    let (alice, bob) = (db.add_user("alice").await, db.add_user("bob").await);
    let mut tx = begin(&db.app, &Actor::user(alice)).await.unwrap();
    let profile = profiles::Profile {
        id: Uuid::now_v7(),
        user_id: alice,
        name: "work".into(),
        description: String::new(),
        model_id: None,
        uses_global_memory: true,
        tools: None,
        skills: None,
        mcp_servers: None,
        created_at: OffsetDateTime::now_utc(),
    };
    profiles::save(&mut tx, &profile).await.unwrap();
    profiles::add_core(&mut tx, alice, Some(profile.id), "rules", "r", "user")
        .await
        .unwrap();
    let memory = memories::Memory {
        id: Uuid::now_v7(),
        user_id: alice,
        profile_id: Some(profile.id),
        kind: "fact".into(),
        title: String::new(),
        body: "likes tea".into(),
        author: "user".into(),
        source_chat_id: None,
        created_at: OffsetDateTime::now_utc(),
        updated_at: OffsetDateTime::now_utc(),
        last_used_at: None,
        retired_at: None,
        replaced_by: None,
    };
    memories::insert(&mut tx, &memory).await.unwrap();
    memories::set_chunks(&mut tx, memory.id, &["likes tea".into()])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    const COUNTS: [&str; 4] = [
        "SELECT count(*) FROM profiles",
        "SELECT count(*) FROM core_memory",
        "SELECT count(*) FROM memories",
        "SELECT count(*) FROM chunks",
    ];
    for (actor, expected) in [
        (Actor::user(alice), 1),
        (Actor::user(bob), 0),
        (Actor::admin(bob), 0),
        (Actor::SERVER, 0),
    ] {
        let mut tx = begin(&db.app, &actor).await.unwrap();
        for query in COUNTS {
            let count: i64 = sqlx::query_scalar(query).fetch_one(&mut *tx).await.unwrap();
            assert_eq!(count, expected, "{query} as {actor:?}");
        }
    }

    // Bob cannot attach his own rows to Alice's profile either.
    let mut tx = begin(&db.app, &Actor::user(bob)).await.unwrap();
    let stolen = memories::Memory {
        id: Uuid::now_v7(),
        user_id: bob,
        ..memory.clone()
    };
    let error = memories::insert(&mut tx, &stolen).await.unwrap_err();
    assert!(error.is_foreign_key_violation(), "{error}");
    drop(tx);

    // Deleting the profile takes everything made from it along.
    let mut tx = begin(&db.app, &Actor::user(alice)).await.unwrap();
    assert!(profiles::delete(&mut tx, alice, profile.id).await.unwrap());
    for query in COUNTS {
        let count: i64 = sqlx::query_scalar(query).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(count, 0, "{query}");
    }
}

/// Not a check but a measurement, for the choice in decision 0004:
/// `cargo test --release -p secret-db -- --ignored --nocapture search_time`
#[tokio::test]
#[ignore]
async fn search_time_with_a_large_memory() {
    let db = TestDb::new().await;
    let alice = db.add_user("alice").await;
    let mut owner = sqlx::PgConnection::connect(&db.owner_url).await.unwrap();
    let (endpoint, model) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO endpoints (id, name, base_url, is_local, max_concurrent, allow_private) VALUES ($1, 'e', 'https://e/v1', false, 1, false)")
        .bind(endpoint).execute(&mut owner).await.unwrap();
    sqlx::query("INSERT INTO models (id, endpoint_id, name) VALUES ($1, $2, 'm')")
        .bind(model)
        .bind(endpoint)
        .execute(&mut owner)
        .await
        .unwrap();
    let mut tx = begin(&db.app, &Actor::user(alice)).await.unwrap();
    let memory = Uuid::now_v7();
    sqlx::query("INSERT INTO memories (id, user_id, kind, title, body, author) VALUES ($1, $2, 'document', 't', 'b', 'user')")
        .bind(memory).bind(alice).execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO chunks (id, user_id, source, memory_id, position, body)
         SELECT gen_random_uuid(), $1, 'document', $2, i, repeat('word' || i || ' ', 100) FROM generate_series(1, 50000) i",
    )
    .bind(alice).bind(memory).execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO embeddings (chunk_id, model_id, user_id, embedding, dims)
         SELECT id, $1, $2, (array_fill((position % 7 + 1)::real, ARRAY[512]) || array_fill(1::real, ARRAY[512]))::halfvec, 1024 FROM chunks",
    )
    .bind(model).bind(alice).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    sqlx::query("ANALYZE").execute(&mut owner).await.unwrap();
    let mut tx = begin(&db.app, &Actor::user(alice)).await.unwrap();
    let reach = memories::Reach {
        user_id: alice,
        profile_id: None,
        global: true,
        sources: vec!["document".into(), "fact".into(), "chat".into()],
        except_chat: None,
    };
    for _ in 0..4 {
        let started = std::time::Instant::now();
        let hits = memories::vector_search(&mut tx, &reach, model, &[1.0; 1024], 0.3, 30)
            .await
            .unwrap();
        let by_meaning = started.elapsed();
        let started = std::time::Instant::now();
        let words = ["word17".to_owned(), "word4000".to_owned()];
        let found = memories::keyword_search(&mut tx, &reach, &words, 30)
            .await
            .unwrap();
        println!(
            "50,000 pieces: {by_meaning:?} by meaning ({}), {:?} by words ({})",
            hits.len(),
            started.elapsed(),
            found.len()
        );
    }
}

#[tokio::test]
async fn commands_approvals_and_tools_are_private_even_from_admins() {
    let db = TestDb::new().await;
    let ann = db.add_user("ann").await;
    let bob = db.add_user("bob").await;
    let mut tx = begin(&db.app, &Actor::user(ann)).await.unwrap();
    for sql in [
        "INSERT INTO chats (id, user_id, title) VALUES ('00000000-0000-0000-0000-000000000001', $1, 't')",
        "INSERT INTO messages (id, chat_id, user_id, role, status, parts, body)
         VALUES ('00000000-0000-0000-0000-000000000002', '00000000-0000-0000-0000-000000000001', $1, 'assistant', 'waiting', '[]', '')",
        "INSERT INTO runs (id, chat_id, user_id, message_id, state, trigger, candidates)
         VALUES ('00000000-0000-0000-0000-000000000003', '00000000-0000-0000-0000-000000000001', $1, '00000000-0000-0000-0000-000000000002', 'waiting', 'user', '{}')",
        "INSERT INTO approvals (id, user_id, chat_id, run_id, call_id, tool, arguments, reason)
         VALUES (gen_random_uuid(), $1, '00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000003', 'c', 't', '{}', 'r')",
        "INSERT INTO commands (id, user_id, tool, command, place, background, state, delivered, permissions)
         VALUES (gen_random_uuid(), $1, 't', 'c', 'host', false, 'ended', true, '{}')",
        "INSERT INTO tool_policies (user_id, tool, policy) VALUES ($1, 't', 'allow')",
        "INSERT INTO custom_tools (id, user_id, name) VALUES ('00000000-0000-0000-0000-000000000004', $1, 'n')",
        "INSERT INTO custom_tool_versions (tool_id, version, user_id, description, parameters, code, author)
         VALUES ('00000000-0000-0000-0000-000000000004', 1, $1, 'd', '{}', 'c', 'user')",
        "INSERT INTO questions (id, user_id, chat_id, run_id, call_id, questions)
         VALUES (gen_random_uuid(), $1, '00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000003', 'q', '[]')",
        "INSERT INTO artifacts (id, user_id, name, media_type) VALUES ('00000000-0000-0000-0000-000000000005', $1, 'n', 'm')",
        "INSERT INTO artifact_versions (artifact_id, version, user_id, size_bytes, sha256, author)
         VALUES ('00000000-0000-0000-0000-000000000005', 1, $1, 1, 'h', 'user')",
        "WITH s AS (INSERT INTO schedules (id, user_id, name, cron, time_zone, text, answer, missed, overlap, enabled, permissions)
         VALUES (gen_random_uuid(), $1, 'n', 'c', 'UTC', 't', true, 'run', 'skip', false, '{}') RETURNING id)
         INSERT INTO schedule_runs (id, schedule_id, user_id, due_at, state, manual) SELECT gen_random_uuid(), id, $1, now(), 'started', false FROM s",
        "WITH w AS (INSERT INTO webhooks (id, user_id, name, source, verification, text, enabled, permissions)
         VALUES (gen_random_uuid(), $1, 'n', 'email', 'none', 't', false, '{}') RETURNING id)
         INSERT INTO webhook_deliveries (id, webhook_id, user_id, headers, body, test, state)
         SELECT gen_random_uuid(), id, $1, '{}', 'b', false, 'done' FROM w",
        "INSERT INTO services (id, user_id, name, command, restart, enabled, permissions)
         VALUES (gen_random_uuid(), $1, 'n', 'c', 'never', false, '{}')",
        "INSERT INTO devices (id, user_id, token, sandbox, name) VALUES (gen_random_uuid(), $1, 't', false, 'n')",
        "INSERT INTO notifications (id, user_id, key, event, title, body)
         VALUES (gen_random_uuid(), $1, 'k', 'waiting', 't', 'b')",
        "INSERT INTO shares (id, user_id, token_hash, name, content) VALUES (gen_random_uuid(), $1, 's', 'n', '{}')",
        "INSERT INTO email_addresses (user_id, token_hash) VALUES ($1, 'h')",
        "INSERT INTO emails (id, user_id, sender, recipients, subject, received_at, size_bytes, attachments, body, sha256, raw)
         VALUES (gen_random_uuid(), $1, 's', 'r', 's', now(), 1, 0, 'b', 'h', 'r')",
        "INSERT INTO mcp_servers (id, user_id, name, enabled, url, policy, tools)
         VALUES (gen_random_uuid(), $1, 'n', true, 'u', 'ask', '[]')",
        "INSERT INTO secrets (id, user_id, name, value) VALUES (gen_random_uuid(), $1, 'n', 'v')",
        "INSERT INTO dictionary (id, user_id, word, author) VALUES (gen_random_uuid(), $1, 'w', 'user')",
        "INSERT INTO skills (user_id, name, description, body, enabled, author) VALUES ($1, 'n', 'd', 'b', true, 'user')",
    ] {
        sqlx::query(sql).bind(ann).execute(&mut *tx).await.expect(sql);
    }
    tx.commit().await.unwrap();
    for (actor, expected) in [
        (Actor::user(ann), 1),
        (Actor::admin(bob), 0),
        (Actor::SERVER, 0),
    ] {
        let mut tx = begin(&db.app, &actor).await.unwrap();
        for sql in [
            "SELECT count(*) FROM approvals",
            "SELECT count(*) FROM commands",
            "SELECT count(*) FROM tool_policies",
            "SELECT count(*) FROM custom_tools",
            "SELECT count(*) FROM custom_tool_versions",
            "SELECT count(*) FROM questions",
            "SELECT count(*) FROM artifacts",
            "SELECT count(*) FROM artifact_versions",
            "SELECT count(*) FROM skills",
            "SELECT count(*) FROM secrets",
            "SELECT count(*) FROM dictionary",
            "SELECT count(*) FROM mcp_servers",
            "SELECT count(*) FROM email_addresses",
            "SELECT count(*) FROM emails",
            "SELECT count(*) FROM schedules",
            "SELECT count(*) FROM shares",
            "SELECT count(*) FROM devices",
            "SELECT count(*) FROM notifications",
            "SELECT count(*) FROM services",
            "SELECT count(*) FROM webhooks",
            "SELECT count(*) FROM webhook_deliveries",
            "SELECT count(*) FROM schedule_runs",
        ] {
            let count: i64 = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap();
            assert_eq!(count, expected, "{sql}");
        }
    }
    let mut tx = begin(&db.app, &Actor::admin(bob)).await.unwrap();
    let approve = sqlx::query("UPDATE approvals SET state = 'approved'");
    assert_eq!(approve.execute(&mut *tx).await.unwrap().rows_affected(), 0);
    let forged =
        sqlx::query("INSERT INTO tool_policies (user_id, tool, policy) VALUES ($1, 'x', 'allow')");
    assert!(forged.bind(ann).execute(&mut *tx).await.is_err());
}
