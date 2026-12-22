use std::sync::Arc;

use secret_db::settings::Target;
use secret_db::testing::TestDb;
use secret_settings::{
    Context, Effective, Kind, Registry, SettingDef, SettingsError, SettingsService, keys,
};
use secret_types::{Actor, Scope};
use serde_json::json;
use uuid::Uuid;

/// One setting allowed everywhere, since no built-in setting uses every scope yet.
fn service(db: &TestDb) -> SettingsService {
    let def = |key, scopes, needs_confirmation| SettingDef {
        key,
        summary: "",
        kind: Kind::Int { min: 0, max: 100 },
        default: || json!(0),
        scopes,
        needs_restart: false,
        needs_confirmation,
    };
    let registry = Registry::new(vec![
        def("t.any", &Scope::ALL, false),
        def("t.guarded", &[Scope::System], true),
    ]);
    SettingsService::new(db.app.clone(), Arc::new(registry))
}

#[tokio::test]
async fn most_specific_scope_wins() {
    let db = TestDb::new().await;
    let s = service(&db);
    let user = db.add_user("alice").await;
    let actor = Actor::admin(user);
    let (profile, chat) = (Uuid::now_v7(), Uuid::now_v7());
    let ctx = Context {
        user: Some(user),
        profile: Some(profile),
        chat: Some(chat),
    };
    let targets = [
        Target::SYSTEM,
        Target::user(user),
        Target::profile(profile, user),
        Target::chat(chat, user),
    ];

    let read = async |ctx: &Context| s.get(&actor, ctx, "t.any").await.unwrap();
    assert_eq!(
        read(&ctx).await,
        Effective {
            value: json!(0),
            source: None
        }
    );

    // Set in an order that is neither ascending nor descending.
    for i in [2, 0, 3, 1] {
        s.set(&actor, &targets[i], "t.any", Some(json!(i + 1)), false)
            .await
            .unwrap();
    }
    // Remove from the most specific down; each removal reveals the next.
    for i in (0..4).rev() {
        let scope = targets[i].scope;
        assert_eq!(
            read(&ctx).await,
            Effective {
                value: json!(i + 1),
                source: Some(scope)
            }
        );
        s.set(&actor, &targets[i], "t.any", None, false)
            .await
            .unwrap();
    }
    assert_eq!(read(&ctx).await.source, None);

    // Another profile's value does not apply.
    s.set(&actor, &targets[2], "t.any", Some(json!(9)), false)
        .await
        .unwrap();
    let elsewhere = Context {
        profile: Some(Uuid::now_v7()),
        ..ctx
    };
    assert_eq!(read(&elsewhere).await.source, None);
}

#[tokio::test]
async fn permissions_scopes_and_values_are_checked() {
    let db = TestDb::new().await;
    let s = service(&db);
    let (alice, bob) = (db.add_user("alice").await, db.add_user("bob").await);
    let set = async |actor: Actor, target: Target, key: &str, value| {
        s.set(&actor, &target, key, Some(json!(value)), false).await
    };

    use SettingsError::*;
    let user = Actor::user(alice);
    assert!(matches!(
        set(user, Target::SYSTEM, "t.any", 1).await,
        Err(NotPermitted(_))
    ));
    assert!(matches!(
        set(user, Target::user(bob), "t.any", 1).await,
        Err(NotOwner)
    ));
    // Being an admin does not open other users' settings.
    assert!(matches!(
        set(Actor::admin(alice), Target::user(bob), "t.any", 1).await,
        Err(NotOwner)
    ));
    assert!(matches!(
        set(user, Target::user(alice), "t.any", 101).await,
        Err(Invalid { .. })
    ));
    assert!(matches!(
        set(user, Target::user(alice), "t.guarded", 1).await,
        Err(WrongScope { .. })
    ));
    assert!(matches!(
        set(user, Target::user(alice), "t.none", 1).await,
        Err(UnknownSetting(_))
    ));
    assert!(
        s.history(&Actor::admin(alice), None, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn guarded_settings_need_confirmation() {
    let db = TestDb::new().await;
    let s = service(&db);
    let admin = Actor::admin(db.add_user("alice").await);
    let set = async |confirmed| {
        s.set(
            &admin,
            &Target::SYSTEM,
            "t.guarded",
            Some(json!(1)),
            confirmed,
        )
        .await
    };
    assert!(matches!(
        set(false).await,
        Err(SettingsError::ConfirmationRequired(_))
    ));
    let change = set(true).await.unwrap().change_id.unwrap();
    assert!(matches!(
        s.undo(&admin, change, false).await,
        Err(SettingsError::ConfirmationRequired(_))
    ));
    s.undo(&admin, change, true).await.unwrap();
}

#[tokio::test]
async fn undo_restores_and_can_itself_be_undone() {
    let db = TestDb::new().await;
    let s = service(&db);
    let (alice, bob) = (db.add_user("alice").await, db.add_user("bob").await);
    let actor = Actor::user(alice);
    let target = Target::user(alice);
    let ctx = Context {
        user: Some(alice),
        ..Default::default()
    };
    let set = async |n: i64| {
        s.set(&actor, &target, "t.any", Some(json!(n)), false)
            .await
            .unwrap()
            .change_id
    };
    let value = async || s.get(&actor, &ctx, "t.any").await.unwrap().value;

    let first = set(1).await.unwrap();
    let second = set(2).await.unwrap();
    assert_eq!(set(2).await, None, "an unchanged value adds no history");

    assert!(matches!(
        s.undo(&actor, first, false).await,
        Err(SettingsError::NotLatest)
    ));
    // Bob cannot learn that the change exists.
    assert!(matches!(
        s.undo(&Actor::admin(bob), second, false).await,
        Err(SettingsError::UnknownChange)
    ));

    let undone = s
        .undo(&actor, second, false)
        .await
        .unwrap()
        .change_id
        .unwrap();
    assert_eq!(value().await, json!(1));
    s.undo(&actor, undone, false).await.unwrap();
    assert_eq!(value().await, json!(2));

    // Undoing a first-time change removes the stored value.
    let other = s
        .set(
            &Actor::user(bob),
            &Target::user(bob),
            "t.any",
            Some(json!(5)),
            false,
        )
        .await
        .unwrap()
        .change_id
        .unwrap();
    s.undo(&Actor::user(bob), other, false).await.unwrap();
    let bobs = Context {
        user: Some(bob),
        ..Default::default()
    };
    assert_eq!(
        s.get(&Actor::user(bob), &bobs, "t.any")
            .await
            .unwrap()
            .source,
        None
    );
}

#[tokio::test]
async fn concurrent_writes_leave_an_unbroken_history() {
    let db = TestDb::new().await;
    let s = service(&db);
    let alice = db.add_user("alice").await;
    let actor = Actor::user(alice);
    let mut tasks = tokio::task::JoinSet::new();
    for n in 1..=30 {
        let s = s.clone();
        tasks.spawn(async move {
            s.set(&actor, &Target::user(alice), "t.any", Some(json!(n)), false)
                .await
                .unwrap()
        });
    }
    tasks.join_all().await;

    let history = s.history(&actor, None, 100).await.unwrap();
    assert_eq!(history.len(), 30);
    for pair in history.windows(2) {
        assert_eq!(pair[0].old_value, pair[1].new_value, "a write was lost");
    }
}

#[tokio::test]
async fn changes_are_announced_after_commit() {
    let db = TestDb::new().await;
    let s = SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()));
    let admin = Actor::admin(db.add_user("alice").await);
    let mut events = s.subscribe();
    let applied = s
        .set(
            &admin,
            &Target::SYSTEM,
            keys::PORT,
            Some(json!(9000)),
            false,
        )
        .await
        .unwrap();
    assert!(applied.needs_restart);
    assert_eq!(events.recv().await.unwrap().key, keys::PORT);
    let read = s
        .get(&Actor::SERVER, &Context::default(), keys::PORT)
        .await
        .unwrap();
    assert_eq!(read.value, json!(9000));
}
