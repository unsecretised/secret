use std::sync::Arc;

use secret_auth::testing::Device;
use secret_auth::{AuthError, AuthService, Credential, SetupCode, SignUp, StatusChange};
use secret_db::settings::Target;
use secret_db::testing::TestDb;
use secret_settings::{Registry, SettingsService, keys};
use secret_types::{Actor, Permission, PermissionSet, Role, UserStatus};
use serde_json::{Value, json};
use uuid::Uuid;

const ORIGIN: &str = "http://localhost:8420";

struct World {
    db: TestDb,
    auth: AuthService,
    settings: SettingsService,
}

impl World {
    async fn new() -> World {
        let db = TestDb::new().await;
        let settings = SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()));
        let auth = AuthService::new(db.app.clone(), settings.clone());
        World { db, auth, settings }
    }

    async fn configure(&self, key: &str, value: Value) {
        self.settings
            .set(&Actor::CONSOLE, &Target::SYSTEM, key, Some(value), true)
            .await
            .unwrap();
    }

    async fn setup_code(&self) -> String {
        match self.auth.new_setup_code().await.unwrap() {
            SetupCode::New(code) => code,
            SetupCode::NotNeeded => panic!("setup is already done"),
        }
    }

    async fn sign_up(
        &self,
        handle: &str,
        code: Option<&str>,
    ) -> Result<(Device, SignUp), AuthError> {
        let (id, challenge) = self.auth.start_sign_up(handle, None, code).await?;
        let mut device = Device::new(ORIGIN);
        let answer = device.register(challenge);
        let result = self
            .auth
            .finish_sign_up(id, &answer, "Test on a Mac")
            .await?;
        Ok((device, result))
    }

    /// A world with one admin.
    async fn with_admin() -> (World, Device, SignUp) {
        let world = World::new().await;
        let code = world.setup_code().await;
        let (device, admin) = world.sign_up("admin", Some(&code)).await.unwrap();
        (world, device, admin)
    }

    async fn add_active_user(&self, handle: &str) -> (Device, SignUp) {
        let (device, sign_up) = self.sign_up(handle, None).await.unwrap();
        self.auth
            .change_status(&Actor::CONSOLE, sign_up.user.id, StatusChange::Approve)
            .await
            .unwrap();
        (device, sign_up)
    }

    async fn sign_in(&self, device: &mut Device, user: Uuid) -> Result<String, AuthError> {
        let user = secret_db::users::User {
            id: user,
            handle: String::new(),
            display_name: String::new(),
            role: Role::User,
            status: UserStatus::Active,
            permissions: PermissionSet::EMPTY,
            created_at: time::OffsetDateTime::now_utc(),
        };
        let credential = self.auth.passkeys(&user).await.unwrap()[0]
            .credential_id
            .clone();
        let (id, challenge) = self.auth.start_sign_in().await?;
        let answer = device.sign_in(challenge, &credential);
        Ok(self.auth.finish_sign_in(id, &answer, "").await?.token)
    }
}

#[tokio::test]
async fn the_first_sign_up_needs_the_setup_code_and_becomes_admin() {
    let w = World::new().await;
    assert!(w.auth.needs_setup().await.unwrap());
    assert!(matches!(
        w.sign_up("eve", None).await,
        Err(AuthError::SetupCodeRequired)
    ));
    assert!(matches!(
        w.sign_up("eve", Some("0000")).await,
        Err(AuthError::BadSetupCode)
    ));

    let old = w.setup_code().await;
    let code = w.setup_code().await;
    assert!(matches!(
        w.sign_up("eve", Some(&old)).await,
        Err(AuthError::BadSetupCode)
    ));

    let (_, admin) = w
        .sign_up("Alice", Some(&code.to_lowercase()))
        .await
        .unwrap();
    assert_eq!(
        (admin.user.role, admin.user.status),
        (Role::Admin, UserStatus::Active)
    );
    assert_eq!(admin.user.handle, "alice");
    assert_eq!(admin.recovery_codes.len(), 10);
    let identity = w.auth.authenticate(&admin.token.unwrap()).await.unwrap();
    assert!(identity.actor.can(Permission::PermissionsManage));

    assert!(!w.auth.needs_setup().await.unwrap());
    assert!(matches!(
        w.auth.new_setup_code().await.unwrap(),
        SetupCode::NotNeeded
    ));
    // A used code gives a later sign-up nothing.
    let (_, next) = w.sign_up("eve", Some(&code)).await.unwrap();
    assert_eq!(
        (next.user.role, next.user.status),
        (Role::User, UserStatus::Pending)
    );
}

#[tokio::test]
async fn a_race_for_the_first_account_has_one_winner() {
    let w = World::new().await;
    let code = w.setup_code().await;
    // More than the connection pool holds, so holding one while waiting for
    // another would show up as a failure.
    let mut ready = Vec::new();
    for n in 0..24 {
        let (id, challenge) = w
            .auth
            .start_sign_up(&format!("user{n}"), None, Some(&code))
            .await
            .unwrap();
        ready.push((id, Device::new(ORIGIN).register(challenge)));
    }
    let mut tasks = tokio::task::JoinSet::new();
    for (id, answer) in ready {
        let auth = w.auth.clone();
        tasks.spawn(async move { auth.finish_sign_up(id, &answer, "").await });
    }
    let results = tasks.join_all().await;
    let admins = results
        .iter()
        .filter(|r| r.as_ref().is_ok_and(|s| s.user.role == Role::Admin))
        .count();
    assert_eq!(admins, 1);
    // The default limit on waiting sign-ups also holds under pressure.
    let pending = results
        .iter()
        .filter(|r| {
            r.as_ref()
                .is_ok_and(|s| s.user.status == UserStatus::Pending)
        })
        .count();
    assert_eq!(pending, 20);
    let refused = |r: &&Result<SignUp, AuthError>| matches!(r, Err(AuthError::SignUpsClosed));
    assert_eq!(results.iter().filter(refused).count(), 3);
}

#[tokio::test]
async fn pending_users_cannot_get_in_until_approved() {
    let (w, _, _) = World::with_admin().await;
    let (mut device, bob) = w.sign_up("bob", None).await.unwrap();
    assert!(bob.token.is_none());
    let id = bob.user.id;
    let attempt = w.sign_in(&mut device, id).await;
    assert!(matches!(attempt, Err(AuthError::AccountPending)));

    w.auth
        .change_status(&Actor::CONSOLE, id, StatusChange::Approve)
        .await
        .unwrap();
    let token = w.sign_in(&mut device, id).await.unwrap();
    let identity = w.auth.authenticate(&token).await.unwrap();
    assert!(identity.actor.can(Permission::SettingsWrite));
    assert!(!identity.actor.can(Permission::SystemConfigure));

    // Suspension ends the session and blocks API tokens at once.
    let scopes = [Permission::SettingsRead].into_iter().collect();
    let api = w
        .auth
        .create_api_token(&identity.user, "t", scopes, None)
        .await
        .unwrap();
    w.auth
        .change_status(&Actor::CONSOLE, id, StatusChange::Suspend)
        .await
        .unwrap();
    assert!(matches!(
        w.auth.authenticate(&token).await,
        Err(AuthError::Unauthenticated)
    ));
    assert!(matches!(
        w.auth.authenticate(&api.token).await,
        Err(AuthError::AccountDisabled(_))
    ));
    assert!(matches!(
        w.sign_in(&mut device, id).await,
        Err(AuthError::AccountDisabled(_))
    ));
    let again = w
        .auth
        .change_status(&Actor::CONSOLE, id, StatusChange::Approve)
        .await;
    assert!(matches!(again, Err(AuthError::WrongStatus { .. })));
    w.auth
        .change_status(&Actor::CONSOLE, id, StatusChange::Reactivate)
        .await
        .unwrap();
    w.auth.authenticate(&api.token).await.unwrap();
}

#[tokio::test]
async fn sign_in_rejects_replays_and_impostors() {
    let (w, mut admin_device, admin) = World::with_admin().await;
    let (mut bob_device, bob) = w.add_active_user("bob").await;
    let key = w.auth.passkeys(&admin.user).await.unwrap()[0]
        .credential_id
        .clone();
    let bob_key = w.auth.passkeys(&bob.user).await.unwrap()[0]
        .credential_id
        .clone();

    let (id, challenge) = w.auth.start_sign_in().await.unwrap();
    let answer = admin_device.sign_in(challenge, &key);
    w.auth.finish_sign_in(id, &answer, "").await.unwrap();
    // The same answer again, with the used ceremony and with a fresh one.
    let replay = w.auth.finish_sign_in(id, &answer, "").await;
    assert!(matches!(replay, Err(AuthError::CeremonyExpired)));
    let (fresh, _) = w.auth.start_sign_in().await.unwrap();
    let replay = w.auth.finish_sign_in(fresh, &answer, "").await;
    assert!(matches!(replay, Err(AuthError::PasskeyRejected)));

    // Bob's signature with the admin's identity attached.
    let (id, challenge) = w.auth.start_sign_in().await.unwrap();
    let mut forged = bob_device.sign_in(challenge, &bob_key);
    forged.response.user_handle = Some(admin.user.id.as_bytes().to_vec());
    let result = w.auth.finish_sign_in(id, &forged, "").await;
    assert!(matches!(result, Err(AuthError::PasskeyRejected)));
    let (id, challenge) = w.auth.start_sign_in().await.unwrap();
    let mut forged = bob_device.sign_in(challenge, &bob_key);
    forged.response.user_handle = Some(admin.user.id.as_bytes().to_vec());
    forged.raw_id = key.clone();
    let result = w.auth.finish_sign_in(id, &forged, "").await;
    assert!(matches!(result, Err(AuthError::PasskeyRejected)));

    // A page on another site.
    let (id, challenge) = w.auth.start_sign_up("carol", None, None).await.unwrap();
    let answer = Device::new("http://localhost:9999").register(challenge);
    let result = w.auth.finish_sign_up(id, &answer, "").await;
    assert!(matches!(result, Err(AuthError::PasskeyRejected)));

    for bad in ["", "secret_session_", "secret_api_00", "nonsense"] {
        assert!(matches!(
            w.auth.authenticate(bad).await,
            Err(AuthError::Unauthenticated)
        ));
    }
}

#[tokio::test]
async fn recovery_codes_work_once_and_end_other_sessions() {
    let (w, _, admin) = World::with_admin().await;
    let old_session = admin.token.unwrap();
    let code = &admin.recovery_codes[3];
    for (handle, code) in [("admin", "wrong"), ("nobody", code.as_str())] {
        let result = w.auth.start_recovery(handle, code).await;
        assert!(matches!(result, Err(AuthError::BadRecoveryCode)));
    }

    // Two attempts with one code: only the first to finish succeeds.
    let mut device = Device::new(ORIGIN);
    let (first, challenge) = w.auth.start_recovery("admin", code).await.unwrap();
    let answer = device.register(challenge);
    let (second, challenge) = w.auth.start_recovery("admin", code).await.unwrap();
    let late = Device::new(ORIGIN).register(challenge);
    let signed_in = w.auth.finish_recovery(first, &answer, "").await.unwrap();
    let result = w.auth.finish_recovery(second, &late, "").await;
    assert!(matches!(result, Err(AuthError::BadRecoveryCode)));

    assert!(matches!(
        w.auth.authenticate(&old_session).await,
        Err(AuthError::Unauthenticated)
    ));
    let identity = w.auth.authenticate(&signed_in.token).await.unwrap();
    assert_eq!(w.auth.passkeys(&identity.user).await.unwrap().len(), 2);
    assert_eq!(w.auth.recovery_codes_left(&identity.user).await.unwrap(), 9);

    // From the command line.
    let code = w.auth.issue_recovery_code("admin").await.unwrap();
    w.auth.start_recovery("admin", &code).await.unwrap();
    let fresh = w.auth.new_recovery_codes(&identity.user).await.unwrap();
    assert!(w.auth.start_recovery("admin", &code).await.is_err());
    w.auth.start_recovery("admin", &fresh[0]).await.unwrap();
}

#[tokio::test]
async fn api_tokens_cannot_exceed_their_scopes_or_their_owner() {
    let (w, _, admin) = World::with_admin().await;
    let (_, bob) = w.add_active_user("bob").await;
    let set = |p: &[Permission]| p.iter().copied().collect::<PermissionSet>();
    let make = async |user, scopes| w.auth.create_api_token(user, "script", scopes, None).await;

    assert!(matches!(
        make(&bob.user, set(&[])).await,
        Err(AuthError::Invalid(_))
    ));
    let beyond = make(&bob.user, set(&[Permission::UsersManage])).await;
    assert!(matches!(beyond, Err(AuthError::NotPermitted(_))));
    let forbidden = make(&admin.user, set(&[Permission::PermissionsManage])).await;
    assert!(matches!(forbidden, Err(AuthError::Invalid(_))));

    let token = make(&admin.user, set(&[Permission::UsersManage]))
        .await
        .unwrap();
    let identity = w.auth.authenticate(&token.token).await.unwrap();
    assert_eq!(identity.credential, Credential::ApiToken(token.id));
    assert!(identity.actor.can(Permission::UsersManage));
    assert!(!identity.actor.can(Permission::SettingsRead));
    // So it cannot touch other admins or make new ones.
    let promote = w
        .auth
        .set_role(&identity.actor, bob.user.id, Role::Admin, true)
        .await;
    assert!(matches!(promote, Err(AuthError::NotPermitted(_))));

    // If the owner loses a permission, so do their tokens.
    let make_admin = w
        .auth
        .set_role(&Actor::CONSOLE, bob.user.id, Role::Admin, true)
        .await;
    make_admin.unwrap();
    w.auth
        .set_role(&Actor::CONSOLE, admin.user.id, Role::User, true)
        .await
        .unwrap();
    let identity = w.auth.authenticate(&token.token).await.unwrap();
    assert!(!identity.actor.can(Permission::UsersManage));

    // Bob cannot see or delete it.
    assert!(w.auth.api_tokens(&bob.user).await.unwrap().is_empty());
    let result = w.auth.delete_api_token(&bob.user, token.id).await;
    assert!(matches!(result, Err(AuthError::NotFound(_))));
    w.auth
        .delete_api_token(&admin.user, token.id)
        .await
        .unwrap();
    assert!(w.auth.authenticate(&token.token).await.is_err());
}

#[tokio::test]
async fn managers_cannot_escalate_and_an_admin_always_remains() {
    let (w, _, admin) = World::with_admin().await;
    let (_, bob) = w.add_active_user("bob").await;
    let (_, carol) = w.add_active_user("carol").await;
    let admin_actor = admin.user.actor();
    let id = bob.user.id;

    let plain = w.auth.users(&bob.user.actor(), None, None, 10).await;
    assert!(matches!(plain, Err(AuthError::NotPermitted(_))));
    let grant = async |permission, confirmed| {
        w.auth
            .set_permission(&admin_actor, id, permission, Some(true), confirmed)
            .await
    };
    assert!(matches!(
        grant(Permission::UsersManage, false).await,
        Err(AuthError::ConfirmationRequired)
    ));
    assert!(matches!(
        grant(Permission::PermissionsManage, true).await,
        Err(AuthError::Invalid(_))
    ));
    let bob = grant(Permission::UsersManage, true).await.unwrap();
    let manager = bob.actor();

    w.auth
        .change_status(&manager, carol.user.id, StatusChange::Suspend)
        .await
        .unwrap();
    let results = [
        w.auth
            .change_status(&manager, admin.user.id, StatusChange::Suspend)
            .await
            .err(),
        w.auth
            .set_role(&manager, carol.user.id, Role::Admin, true)
            .await
            .err(),
        w.auth
            .delete_user(&manager, admin.user.id, true)
            .await
            .err(),
    ];
    for error in results {
        assert!(
            matches!(error, Some(AuthError::NotPermitted(_))),
            "{error:?}"
        );
    }
    let own = w
        .auth
        .set_role(&admin_actor, admin.user.id, Role::User, true)
        .await;
    assert!(matches!(own, Err(AuthError::OwnAccount)));
    let last = w
        .auth
        .delete_user(&Actor::CONSOLE, admin.user.id, true)
        .await;
    assert!(matches!(last, Err(AuthError::LastAdmin)));

    // Two admins removing each other at the same moment.
    let bob = w
        .auth
        .set_role(&admin_actor, id, Role::Admin, true)
        .await
        .unwrap();
    let bob_actor = bob.actor();
    let (a, b) = tokio::join!(
        w.auth
            .change_status(&admin_actor, id, StatusChange::Suspend),
        w.auth
            .change_status(&bob_actor, admin.user.id, StatusChange::Suspend),
    );
    assert_eq!(u8::from(a.is_ok()) + u8::from(b.is_ok()), 1);
}

#[tokio::test]
async fn passkeys_can_be_managed_but_never_all_removed() {
    let (w, _, admin) = World::with_admin().await;
    let (_, bob) = w.add_active_user("bob").await;
    let user = &admin.user;
    let first = w.auth.passkeys(user).await.unwrap().remove(0);
    assert_eq!(first.name, "Mac");
    assert!(matches!(
        w.auth.delete_passkey(user, first.id).await,
        Err(AuthError::LastPasskey)
    ));

    // Someone else cannot finish, see, rename, or delete it.
    let (id, challenge) = w.auth.start_add_passkey(user).await.unwrap();
    let answer = Device::new(ORIGIN).register(challenge);
    let stolen = w.auth.finish_add_passkey(&bob.user, id, &answer, "").await;
    assert!(matches!(stolen, Err(AuthError::CeremonyExpired)));
    let rename = w.auth.rename_passkey(&bob.user, first.id, "x").await;
    assert!(matches!(rename, Err(AuthError::NotFound(_))));
    let delete = w.auth.delete_passkey(&bob.user, first.id).await;
    assert!(matches!(delete, Err(AuthError::NotFound(_))));

    let (id, challenge) = w.auth.start_add_passkey(user).await.unwrap();
    let answer = Device::new(ORIGIN).register(challenge);
    let second = w
        .auth
        .finish_add_passkey(user, id, &answer, "iPhone")
        .await
        .unwrap();
    w.auth
        .rename_passkey(user, second, " Phone ")
        .await
        .unwrap();
    assert_eq!(w.auth.passkeys(user).await.unwrap()[1].name, "Phone");
    let (a, b) = tokio::join!(
        w.auth.delete_passkey(user, first.id),
        w.auth.delete_passkey(user, second),
    );
    assert_eq!(u8::from(a.is_ok()) + u8::from(b.is_ok()), 1);
    assert_eq!(w.auth.passkeys(user).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_new_domain_stops_old_passkeys() {
    let (w, mut device, admin) = World::with_admin().await;
    w.configure(keys::PASSKEY_DOMAIN, json!("example.com"))
        .await;
    assert!(matches!(
        w.auth.start_sign_in().await,
        Err(AuthError::Misconfigured(_))
    ));
    w.configure(keys::PUBLIC_URL, json!("https://secret.example.com"))
        .await;
    assert_eq!(w.auth.count_passkeys("example.com").await.unwrap(), (0, 1));

    let key = w.auth.passkeys(&admin.user).await.unwrap()[0]
        .credential_id
        .clone();
    let (id, challenge) = w.auth.start_sign_in().await.unwrap();
    let answer = device.sign_in(challenge, &key);
    let result = w.auth.finish_sign_in(id, &answer, "").await;
    assert!(matches!(result, Err(AuthError::PasskeyRejected)));

    // The website, and an Apple app, which reports the bare domain.
    for (handle, origin) in [
        ("web", "https://secret.example.com"),
        ("app", "https://example.com"),
    ] {
        let (id, challenge) = w.auth.start_sign_up(handle, None, None).await.unwrap();
        let answer = Device::new(origin).register(challenge);
        w.auth.finish_sign_up(id, &answer, "").await.unwrap();
    }
}

#[tokio::test]
async fn sessions_expire_when_idle_and_can_be_ended() {
    let (w, mut device, admin) = World::with_admin().await;
    let first = admin.token.clone().unwrap();
    let second = w.sign_in(&mut device, admin.user.id).await.unwrap();
    let sessions = w.auth.sessions(&admin.user).await.unwrap();
    assert_eq!(sessions.len(), 2);

    let Credential::Session(id) = w.auth.authenticate(&second).await.unwrap().credential else {
        panic!("not a session");
    };
    w.auth.end_session(&admin.user, id).await.unwrap();
    assert!(w.auth.authenticate(&second).await.is_err());

    let mut tx = secret_db::begin_auth(&w.db.app, &Actor::SERVER)
        .await
        .unwrap();
    secret_db::testing::age_sessions(&mut tx, 29).await;
    tx.commit().await.unwrap();
    // Use within the limit counts as activity.
    w.auth.authenticate(&first).await.unwrap();
    let mut tx = secret_db::begin_auth(&w.db.app, &Actor::SERVER)
        .await
        .unwrap();
    secret_db::testing::age_sessions(&mut tx, 29).await;
    tx.commit().await.unwrap();
    w.auth.authenticate(&first).await.unwrap();

    let mut tx = secret_db::begin_auth(&w.db.app, &Actor::SERVER)
        .await
        .unwrap();
    secret_db::testing::age_sessions(&mut tx, 31).await;
    tx.commit().await.unwrap();
    assert!(w.auth.authenticate(&first).await.is_err());
    w.auth.delete_expired_sessions().await.unwrap();
}

#[tokio::test]
async fn sign_ups_can_be_closed() {
    let (w, _, _) = World::with_admin().await;
    w.configure(keys::ALLOW_SIGN_UPS, json!(false)).await;
    assert!(matches!(
        w.sign_up("bob", None).await,
        Err(AuthError::SignUpsClosed)
    ));
    w.configure(keys::ALLOW_SIGN_UPS, json!(true)).await;
    assert!(matches!(
        w.sign_up("ADMIN", None).await,
        Err(AuthError::HandleTaken)
    ));
    for bad in ["", "-a", "a b", "é", &"x".repeat(33)] {
        assert!(
            matches!(w.sign_up(bad, None).await, Err(AuthError::Invalid(_))),
            "{bad}"
        );
    }
}
