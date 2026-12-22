use std::sync::Arc;

use secret_db::auth::{self as store, ApiToken, Passkey as StoredPasskey, Session};
use secret_db::users::{self, User};
use secret_db::{DbError, PgConnection, PgPool, audit, begin, begin_auth, lock};
use secret_settings::{SettingsError, SettingsService, keys};
use secret_types::{Actor, Permission, PermissionSet, Role, UserStatus};
use serde_json::json;
use time::OffsetDateTime;
use url::Url;
use uuid::Uuid;
use webauthn_rs::prelude::{
    CreationChallengeResponse, DiscoverableKey, Passkey, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential, RequestChallengeResponse, Webauthn, WebauthnBuilder,
};

use crate::ceremonies::{Ceremonies, Ceremony};
use crate::codes;

const RECOVERY_CODES: usize = 10;
const SETUP_CODE_HOURS: i32 = 24;
const MAX_PASSKEYS: usize = 20;
const MAX_API_TOKENS: usize = 100;

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("new sign-ups are not being accepted")]
    SignUpsClosed,
    #[error("the first account needs the setup code printed by `secret onboard`")]
    SetupCodeRequired,
    #[error("that setup code is not valid; run `secret setup-code` for a new one")]
    BadSetupCode,
    #[error("that handle is taken")]
    HandleTaken,
    #[error("{0}")]
    Invalid(String),
    #[error("this took too long or was already used; start again")]
    CeremonyExpired,
    #[error("the passkey could not be verified")]
    PasskeyRejected,
    #[error("that passkey is already registered")]
    PasskeyTaken,
    #[error("the handle or recovery code is wrong")]
    BadRecoveryCode,
    #[error("this account is waiting for an admin's approval")]
    AccountPending,
    #[error("this account is {}", .0.as_str())]
    AccountDisabled(UserStatus),
    #[error("not signed in, or the session has ended")]
    Unauthenticated,
    #[error("this needs the {} permission", .0.as_str())]
    NotPermitted(Permission),
    #[error("this cannot be done to your own account")]
    OwnAccount,
    #[error("this would leave no active admin")]
    LastAdmin,
    #[error("this is your only passkey; add another before removing it")]
    LastPasskey,
    #[error("a user who is {} cannot be {action}", .status.as_str())]
    WrongStatus {
        status: UserStatus,
        action: &'static str,
    },
    #[error("this affects security, so it must be confirmed")]
    ConfirmationRequired,
    #[error("there is no such {0}")]
    NotFound(&'static str),
    #[error("too many requests in progress; try again shortly")]
    Busy,
    #[error("passkeys are not configured correctly: {0}")]
    Misconfigured(String),
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Db(#[from] DbError),
}

pub type Result<T> = std::result::Result<T, AuthError>;

/// How a request proved who it is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credential {
    Session(Uuid),
    ApiToken(Uuid),
    /// `secret serve --dev`.
    Development,
}

#[derive(Debug, Clone)]
pub struct Identity {
    pub user: User,
    /// The user, limited to what this credential allows.
    pub actor: Actor,
    pub credential: Credential,
}

/// A successful sign-in. The token is shown once and stored only as a hash.
#[derive(Debug, Clone)]
pub struct SignIn {
    pub token: String,
    pub user: User,
}

#[derive(Debug, Clone)]
pub struct SignUp {
    pub user: User,
    /// `None` if an admin must approve the account first.
    pub token: Option<String>,
    /// Shown once.
    pub recovery_codes: Vec<String>,
}

pub struct NewApiToken {
    pub id: Uuid,
    /// Shown once.
    pub token: String,
}

pub enum SetupCode {
    New(String),
    /// Someone has already signed up.
    NotNeeded,
}

/// Who may sign up. Read before opening a transaction: reading settings needs
/// a connection of its own, and waiting for one while holding another could
/// use up the pool.
struct SignUpPolicy {
    open: bool,
    max_pending: i64,
}

#[derive(Clone)]
pub struct AuthService {
    pub(crate) pool: PgPool,
    settings: SettingsService,
    ceremonies: Arc<Ceremonies>,
}

fn check_text(what: &str, value: &str, max: usize) -> Result<String> {
    let value = value.trim();
    let length = value.chars().count();
    if length == 0 || length > max || value.chars().any(char::is_control) {
        return Err(AuthError::Invalid(format!(
            "{what} must be 1 to {max} characters"
        )));
    }
    Ok(value.to_owned())
}

fn check_handle(handle: &str) -> Result<String> {
    let handle = handle.trim().to_lowercase();
    let ok = (1..=32).contains(&handle.len())
        && handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
        && handle.as_bytes()[0].is_ascii_alphanumeric();
    if ok {
        Ok(handle)
    } else {
        Err(AuthError::Invalid(
            "handle must be 1 to 32 letters, digits, dots, dashes, or underscores, starting with a letter or digit".into(),
        ))
    }
}

/// An error for anyone who may not sign in.
fn check_active(user: &User) -> Result<()> {
    match user.status {
        UserStatus::Active => Ok(()),
        UserStatus::Pending => Err(AuthError::AccountPending),
        status => Err(AuthError::AccountDisabled(status)),
    }
}

impl AuthService {
    pub fn new(pool: PgPool, settings: SettingsService) -> Self {
        AuthService {
            pool,
            settings,
            ceremonies: Arc::default(),
        }
    }

    async fn text_setting(&self, key: &str) -> Result<String> {
        let value = self.settings.system(key).await?;
        Ok(value.as_str().expect("validated as text").to_owned())
    }

    async fn int_setting(&self, key: &str) -> Result<i64> {
        let value = self.settings.system(key).await?;
        Ok(value.as_i64().expect("validated as an integer"))
    }

    /// Built from current settings each time, so changes apply at once.
    /// Returns the verifier and the domain that passkeys belong to.
    async fn webauthn(&self) -> Result<(Webauthn, String)> {
        let domain = self.text_setting(keys::PASSKEY_DOMAIN).await?;
        let url = self.text_setting(keys::PUBLIC_URL).await?;
        let bad = |e: &dyn std::fmt::Display| AuthError::Misconfigured(e.to_string());
        let origin = Url::parse(&url).map_err(|e| bad(&e))?;
        // Apple apps report the passkey domain itself as their origin.
        let app_origin = Url::parse(&format!("https://{domain}")).map_err(|e| bad(&e))?;
        let webauthn = WebauthnBuilder::new(&domain, &origin)
            .and_then(|b| b.rp_name("Secret").append_allowed_origin(&app_origin).build())
            .map_err(|_| {
                bad(&format!(
                    "auth.passkey_domain ({domain}) must be the host in auth.public_url ({url}) or a parent of it"
                ))
            })?;
        Ok((webauthn, domain))
    }

    fn start_registration(
        &self,
        webauthn: &Webauthn,
        user_id: Uuid,
        handle: &str,
        display_name: &str,
        existing: &[StoredPasskey],
    ) -> Result<(CreationChallengeResponse, PasskeyRegistration)> {
        let exclude = existing.iter().map(|p| p.credential_id.clone());
        let (mut challenge, state) = webauthn
            .start_passkey_registration(user_id, handle, display_name, Some(exclude.collect()))
            .map_err(|e| AuthError::Misconfigured(e.to_string()))?;
        // Sign-in does not ask for a handle, so the device must be able to
        // find the passkey by itself.
        if let Some(selection) = &mut challenge.public_key.authenticator_selection {
            selection.require_resident_key = true;
            selection.resident_key = serde_json::from_value(json!("required")).ok();
        }
        Ok((challenge, state))
    }

    fn begin_ceremony(&self, ceremony: Ceremony) -> Result<Uuid> {
        self.ceremonies.begin(ceremony).ok_or(AuthError::Busy)
    }

    // ---- Setup code ----

    pub async fn needs_setup(&self) -> Result<bool> {
        let mut tx = begin(&self.pool, &Actor::SERVER).await?;
        Ok(users::count(&mut tx, None).await? == 0)
    }

    /// Replaces the code that lets the first person sign up as admin.
    /// Only for the local command line.
    pub async fn new_setup_code(&self) -> Result<SetupCode> {
        let mut tx = begin_auth(&self.pool, &Actor::CONSOLE).await?;
        lock(&mut tx, "sign-up").await?;
        if users::count(&mut tx, None).await? > 0 {
            return Ok(SetupCode::NotNeeded);
        }
        let code = codes::new_code();
        store::set_setup_code(&mut tx, &codes::hash_code(&code), SETUP_CODE_HOURS).await?;
        audit::record(&mut tx, &Actor::CONSOLE, "setup_code.create", "", json!({})).await?;
        commit(tx).await?;
        Ok(SetupCode::New(code))
    }

    // ---- Sign-up ----

    pub async fn sign_ups_open(&self) -> Result<bool> {
        let allowed = self.settings.system(keys::ALLOW_SIGN_UPS).await?;
        Ok(allowed.as_bool().expect("validated as a boolean"))
    }

    async fn sign_up_policy(&self) -> Result<SignUpPolicy> {
        Ok(SignUpPolicy {
            open: self.sign_ups_open().await?,
            max_pending: self.int_setting(keys::MAX_PENDING_SIGN_UPS).await?,
        })
    }

    pub async fn start_sign_up(
        &self,
        handle: &str,
        display_name: Option<&str>,
        setup_code: Option<&str>,
    ) -> Result<(Uuid, CreationChallengeResponse)> {
        let handle = check_handle(handle)?;
        let display_name = match display_name.filter(|n| !n.trim().is_empty()) {
            Some(name) => check_text("display_name", name, 64)?,
            None => handle.clone(),
        };
        let setup_code_hash = setup_code
            .filter(|c| !c.trim().is_empty())
            .map(codes::hash_code);
        let (webauthn, domain) = self.webauthn().await?;

        // Checked again at the end. This spares people a wasted passkey.
        let policy = self.sign_up_policy().await?;
        let mut tx = begin_auth(&self.pool, &Actor::SERVER).await?;
        admit(&mut tx, &policy, setup_code_hash.as_deref()).await?;
        if users::find(&mut tx, &handle).await?.is_some() {
            return Err(AuthError::HandleTaken);
        }
        drop(tx);

        let user_id = Uuid::now_v7();
        let (challenge, state) =
            self.start_registration(&webauthn, user_id, &handle, &display_name, &[])?;
        let id = self.begin_ceremony(Ceremony::SignUp {
            user_id,
            handle,
            display_name,
            setup_code_hash,
            state,
            domain,
        })?;
        Ok((id, challenge))
    }

    pub async fn finish_sign_up(
        &self,
        ceremony_id: Uuid,
        credential: &RegisterPublicKeyCredential,
        client: &str,
    ) -> Result<SignUp> {
        let Some(Ceremony::SignUp {
            user_id,
            handle,
            display_name,
            setup_code_hash,
            state,
            domain,
        }) = self.ceremonies.take(ceremony_id)
        else {
            return Err(AuthError::CeremonyExpired);
        };
        let passkey = self.verify_registration(credential, &state).await?;

        let policy = self.sign_up_policy().await?;
        let actor = Actor::user(user_id);
        let mut tx = begin_auth(&self.pool, &actor).await?;
        // One at a time, or two people could both become the first admin.
        lock(&mut tx, "sign-up").await?;
        let (role, status) = admit(&mut tx, &policy, setup_code_hash.as_deref()).await?;
        users::insert(&mut tx, user_id, &handle, &display_name, role, status)
            .await
            .map_err(|e| unique(e, AuthError::HandleTaken))?;
        if role == Role::Admin {
            store::delete_setup_code(&mut tx).await?;
        }
        self.store_passkey(&mut tx, user_id, &passkey, &domain, client)
            .await?;
        let recovery_codes = replace_recovery_codes(&mut tx, user_id).await?;
        let token = match status {
            UserStatus::Active => Some(new_session(&mut tx, user_id, client).await?),
            _ => None,
        };
        let detail = json!({ "handle": handle, "role": role, "status": status });
        audit::record(
            &mut tx,
            &actor,
            "user.sign_up",
            &user_id.to_string(),
            detail,
        )
        .await?;
        let user = users::get(&mut tx, user_id)
            .await?
            .ok_or(AuthError::NotFound("user"))?;
        commit(tx).await?;
        Ok(SignUp {
            user,
            token,
            recovery_codes,
        })
    }

    async fn verify_registration(
        &self,
        credential: &RegisterPublicKeyCredential,
        state: &PasskeyRegistration,
    ) -> Result<Passkey> {
        let (webauthn, _) = self.webauthn().await?;
        webauthn
            .finish_passkey_registration(credential, state)
            .map_err(|error| {
                tracing::info!(%error, "passkey registration rejected");
                AuthError::PasskeyRejected
            })
    }

    async fn store_passkey(
        &self,
        tx: &mut PgConnection,
        user_id: Uuid,
        passkey: &Passkey,
        domain: &str,
        client: &str,
    ) -> Result<Uuid> {
        let name = describe_client(client);
        let credential = serde_json::to_value(passkey).expect("passkeys are serialisable");
        store::insert_passkey(tx, user_id, name, domain, passkey.cred_id(), &credential)
            .await
            .map_err(|e| unique(e, AuthError::PasskeyTaken))
    }

    // ---- Sign-in ----

    pub async fn start_sign_in(&self) -> Result<(Uuid, RequestChallengeResponse)> {
        let (webauthn, domain) = self.webauthn().await?;
        let (mut challenge, state) = webauthn
            .start_discoverable_authentication()
            .map_err(|e| AuthError::Misconfigured(e.to_string()))?;
        // The library assumes autofill. Clients choose how to ask instead.
        challenge.mediation = None;
        let id = self.begin_ceremony(Ceremony::SignIn { state, domain })?;
        Ok((id, challenge))
    }

    pub async fn finish_sign_in(
        &self,
        ceremony_id: Uuid,
        credential: &PublicKeyCredential,
        client: &str,
    ) -> Result<SignIn> {
        let Some(Ceremony::SignIn { state, domain }) = self.ceremonies.take(ceremony_id) else {
            return Err(AuthError::CeremonyExpired);
        };
        let (webauthn, _) = self.webauthn().await?;
        let rejected = |error: &dyn std::fmt::Display| {
            tracing::info!(%error, "sign-in rejected");
            AuthError::PasskeyRejected
        };
        // Claimed by the client, and proven by the signature check below.
        let (user_id, credential_id) = webauthn
            .identify_discoverable_authentication(credential)
            .map_err(|e| rejected(&e))?;

        let mut tx = begin_auth(&self.pool, &Actor::user(user_id)).await?;
        let stored = store::passkey_for_sign_in(&mut tx, user_id, credential_id, &domain)
            .await?
            .ok_or_else(|| rejected(&"unknown passkey"))?;
        let mut passkey: Passkey =
            serde_json::from_value(stored.credential).map_err(|e| rejected(&e))?;
        let result = webauthn
            .finish_discoverable_authentication_v2(
                credential,
                state,
                DiscoverableKey::from(&passkey),
            )
            .map_err(|e| rejected(&e))?;
        passkey.update_credential(&result);
        let updated = serde_json::to_value(&passkey).expect("passkeys are serialisable");
        store::passkey_used(&mut tx, stored.id, &updated).await?;

        let user = users::get(&mut tx, user_id)
            .await?
            .ok_or_else(|| rejected(&"no such user"))?;
        check_active(&user)?;
        let token = new_session(&mut tx, user_id, client).await?;
        audit::record(
            &mut tx,
            &user.actor(),
            "session.create",
            &user_id.to_string(),
            json!({ "passkey": stored.id }),
        )
        .await?;
        commit(tx).await?;
        Ok(SignIn { token, user })
    }

    // ---- Recovery ----

    pub async fn start_recovery(
        &self,
        handle: &str,
        code: &str,
    ) -> Result<(Uuid, CreationChallengeResponse)> {
        let (webauthn, domain) = self.webauthn().await?;
        let hash = codes::hash_code(code);
        let mut tx = begin_auth(&self.pool, &Actor::SERVER).await?;
        // The same error for both, so this does not reveal who has an account.
        let user = users::find(&mut tx, handle.trim())
            .await?
            .ok_or(AuthError::BadRecoveryCode)?;
        if !store::recovery_code_exists(&mut tx, user.id, &hash).await? {
            return Err(AuthError::BadRecoveryCode);
        }
        check_active(&user)?;
        let existing = store::passkeys(&mut tx, user.id).await?;
        drop(tx);
        let (challenge, state) = self.start_registration(
            &webauthn,
            user.id,
            &user.handle,
            &user.display_name,
            &existing,
        )?;
        let id = self.begin_ceremony(Ceremony::AddPasskey {
            user_id: user.id,
            recovery_code_hash: Some(hash),
            state,
            domain,
        })?;
        Ok((id, challenge))
    }

    /// Uses up the code, adds the passkey, and ends all other sessions, since
    /// whoever holds the lost device may still be signed in.
    pub async fn finish_recovery(
        &self,
        ceremony_id: Uuid,
        credential: &RegisterPublicKeyCredential,
        client: &str,
    ) -> Result<SignIn> {
        let Some(Ceremony::AddPasskey {
            user_id,
            recovery_code_hash: Some(hash),
            state,
            domain,
        }) = self.ceremonies.take(ceremony_id)
        else {
            return Err(AuthError::CeremonyExpired);
        };
        let passkey = self.verify_registration(credential, &state).await?;
        let mut tx = begin_auth(&self.pool, &Actor::user(user_id)).await?;
        if !store::take_recovery_code(&mut tx, user_id, &hash).await? {
            return Err(AuthError::BadRecoveryCode);
        }
        let user = users::get(&mut tx, user_id)
            .await?
            .ok_or(AuthError::BadRecoveryCode)?;
        check_active(&user)?;
        self.store_passkey(&mut tx, user_id, &passkey, &domain, client)
            .await?;
        store::delete_sessions(&mut tx, user_id).await?;
        let token = new_session(&mut tx, user_id, client).await?;
        audit::record(
            &mut tx,
            &user.actor(),
            "user.recover",
            &user_id.to_string(),
            json!({}),
        )
        .await?;
        commit(tx).await?;
        Ok(SignIn { token, user })
    }

    // ---- Requests ----

    pub async fn authenticate(&self, token: &str) -> Result<Identity> {
        let hash = codes::hash(token);
        let idle_days = self.int_setting(keys::SESSION_IDLE_DAYS).await?;
        let mut tx = begin_auth(&self.pool, &Actor::SERVER).await?;
        let (credential, user_id, limit) = if token.starts_with(codes::SESSION_PREFIX) {
            let (id, user_id) = store::use_session(&mut tx, &hash, idle_days)
                .await?
                .ok_or(AuthError::Unauthenticated)?;
            (Credential::Session(id), user_id, PermissionSet::ALL)
        } else if token.starts_with(codes::API_PREFIX) {
            let (id, user_id, scopes) = store::use_api_token(&mut tx, &hash)
                .await?
                .ok_or(AuthError::Unauthenticated)?;
            let scopes = scopes.iter().filter_map(|s| Permission::parse(s));
            (Credential::ApiToken(id), user_id, scopes.collect())
        } else {
            return Err(AuthError::Unauthenticated);
        };
        let user = users::get_any(&mut tx, user_id)
            .await?
            .ok_or(AuthError::Unauthenticated)?;
        // Checked on every request, so a suspension applies at once.
        check_active(&user)?;
        commit(tx).await?;
        let mut actor = user.actor();
        actor.permissions = actor.permissions.intersect(limit);
        Ok(Identity {
            user,
            actor,
            credential,
        })
    }

    pub async fn development_identity(&self, user_id: Uuid) -> Result<Identity> {
        let mut tx = begin(&self.pool, &Actor::SERVER).await?;
        let user = users::get_any(&mut tx, user_id)
            .await?
            .ok_or(AuthError::Unauthenticated)?;
        Ok(Identity {
            actor: user.actor(),
            user,
            credential: Credential::Development,
        })
    }

    // ---- Your own account ----

    pub async fn start_add_passkey(
        &self,
        user: &User,
    ) -> Result<(Uuid, CreationChallengeResponse)> {
        let (webauthn, domain) = self.webauthn().await?;
        let mut tx = begin(&self.pool, &user.actor()).await?;
        let existing = store::passkeys(&mut tx, user.id).await?;
        drop(tx);
        if existing.len() >= MAX_PASSKEYS {
            return Err(AuthError::Invalid(format!(
                "you can have at most {MAX_PASSKEYS} passkeys"
            )));
        }
        let (challenge, state) = self.start_registration(
            &webauthn,
            user.id,
            &user.handle,
            &user.display_name,
            &existing,
        )?;
        let id = self.begin_ceremony(Ceremony::AddPasskey {
            user_id: user.id,
            recovery_code_hash: None,
            state,
            domain,
        })?;
        Ok((id, challenge))
    }

    pub async fn finish_add_passkey(
        &self,
        user: &User,
        ceremony_id: Uuid,
        credential: &RegisterPublicKeyCredential,
        client: &str,
    ) -> Result<Uuid> {
        let Some(Ceremony::AddPasskey {
            user_id,
            recovery_code_hash: None,
            state,
            domain,
        }) = self.ceremonies.take(ceremony_id)
        else {
            return Err(AuthError::CeremonyExpired);
        };
        if user_id != user.id {
            return Err(AuthError::CeremonyExpired);
        }
        let passkey = self.verify_registration(credential, &state).await?;
        let mut tx = begin(&self.pool, &user.actor()).await?;
        let id = self
            .store_passkey(&mut tx, user.id, &passkey, &domain, client)
            .await?;
        audit::record(
            &mut tx,
            &user.actor(),
            "passkey.add",
            &id.to_string(),
            json!({}),
        )
        .await?;
        commit(tx).await?;
        Ok(id)
    }

    pub async fn passkeys(&self, user: &User) -> Result<Vec<StoredPasskey>> {
        let mut tx = begin(&self.pool, &user.actor()).await?;
        Ok(store::passkeys(&mut tx, user.id).await?)
    }

    pub async fn rename_passkey(&self, user: &User, id: Uuid, name: &str) -> Result<()> {
        let name = check_text("name", name, 100)?;
        let mut tx = begin(&self.pool, &user.actor()).await?;
        if !store::rename_passkey(&mut tx, user.id, id, &name).await? {
            return Err(AuthError::NotFound("passkey"));
        }
        commit(tx).await
    }

    pub async fn delete_passkey(&self, user: &User, id: Uuid) -> Result<()> {
        let domain = self.text_setting(keys::PASSKEY_DOMAIN).await?;
        let mut tx = begin(&self.pool, &user.actor()).await?;
        // Two removals at once could otherwise leave none.
        lock(&mut tx, &format!("passkeys:{}", user.id)).await?;
        if !store::delete_passkey(&mut tx, user.id, id).await? {
            return Err(AuthError::NotFound("passkey"));
        }
        // Passkeys from an earlier domain cannot sign in, so they do not count.
        let left = store::passkeys(&mut tx, user.id).await?;
        if !left.iter().any(|p| p.domain == domain) {
            return Err(AuthError::LastPasskey);
        }
        audit::record(
            &mut tx,
            &user.actor(),
            "passkey.delete",
            &id.to_string(),
            json!({}),
        )
        .await?;
        commit(tx).await
    }

    pub async fn sessions(&self, user: &User) -> Result<Vec<Session>> {
        let idle_days = self.int_setting(keys::SESSION_IDLE_DAYS).await?;
        let mut tx = begin(&self.pool, &user.actor()).await?;
        Ok(store::sessions(&mut tx, user.id, idle_days).await?)
    }

    pub async fn end_session(&self, user: &User, id: Uuid) -> Result<()> {
        let mut tx = begin(&self.pool, &user.actor()).await?;
        if !store::delete_session(&mut tx, user.id, id).await? {
            return Err(AuthError::NotFound("session"));
        }
        audit::record(
            &mut tx,
            &user.actor(),
            "session.end",
            &id.to_string(),
            json!({}),
        )
        .await?;
        commit(tx).await
    }

    /// Replaces all recovery codes with new ones.
    pub async fn new_recovery_codes(&self, user: &User) -> Result<Vec<String>> {
        let mut tx = begin(&self.pool, &user.actor()).await?;
        let new = replace_recovery_codes(&mut tx, user.id).await?;
        let target = user.id.to_string();
        audit::record(
            &mut tx,
            &user.actor(),
            "recovery_codes.replace",
            &target,
            json!({}),
        )
        .await?;
        commit(tx).await?;
        Ok(new)
    }

    pub async fn recovery_codes_left(&self, user: &User) -> Result<i64> {
        let mut tx = begin(&self.pool, &user.actor()).await?;
        Ok(store::count_recovery_codes(&mut tx, user.id).await?)
    }

    pub async fn create_api_token(
        &self,
        user: &User,
        name: &str,
        scopes: PermissionSet,
        expires_at: Option<OffsetDateTime>,
    ) -> Result<NewApiToken> {
        let name = check_text("name", name, 100)?;
        if scopes == PermissionSet::EMPTY {
            return Err(AuthError::Invalid("scopes must not be empty".into()));
        }
        for scope in scopes.iter() {
            if !scope.grantable() {
                return Err(AuthError::Invalid(format!(
                    "{} cannot be given to an API token",
                    scope.as_str()
                )));
            }
            if !user.permissions.contains(scope) {
                return Err(AuthError::NotPermitted(scope));
            }
        }
        if expires_at.is_some_and(|t| t <= OffsetDateTime::now_utc()) {
            return Err(AuthError::Invalid(
                "expires_at must be in the future".into(),
            ));
        }
        let token = codes::new_token(codes::API_PREFIX);
        let mut tx = begin(&self.pool, &user.actor()).await?;
        if store::api_tokens(&mut tx, user.id).await?.len() >= MAX_API_TOKENS {
            return Err(AuthError::Invalid(format!(
                "you can have at most {MAX_API_TOKENS} API tokens"
            )));
        }
        let hash = codes::hash(&token);
        let id =
            store::insert_api_token(&mut tx, user.id, &name, &hash, scopes, expires_at).await?;
        let scopes: Vec<_> = scopes.iter().collect();
        let detail = json!({ "name": name, "scopes": scopes });
        audit::record(
            &mut tx,
            &user.actor(),
            "api_token.create",
            &id.to_string(),
            detail,
        )
        .await?;
        commit(tx).await?;
        Ok(NewApiToken { id, token })
    }

    pub async fn api_tokens(&self, user: &User) -> Result<Vec<ApiToken>> {
        let mut tx = begin(&self.pool, &user.actor()).await?;
        Ok(store::api_tokens(&mut tx, user.id).await?)
    }

    pub async fn delete_api_token(&self, user: &User, id: Uuid) -> Result<()> {
        let mut tx = begin(&self.pool, &user.actor()).await?;
        if !store::delete_api_token(&mut tx, user.id, id).await? {
            return Err(AuthError::NotFound("API token"));
        }
        audit::record(
            &mut tx,
            &user.actor(),
            "api_token.delete",
            &id.to_string(),
            json!({}),
        )
        .await?;
        commit(tx).await
    }

    // ---- Upkeep ----

    pub async fn delete_expired_sessions(&self) -> Result<()> {
        let idle_days = self.int_setting(keys::SESSION_IDLE_DAYS).await?;
        let mut tx = begin_auth(&self.pool, &Actor::SERVER).await?;
        store::delete_expired_sessions(&mut tx, idle_days).await?;
        commit(tx).await
    }

    /// Passkeys that work on `domain`, and those that do not.
    pub async fn count_passkeys(&self, domain: &str) -> Result<(i64, i64)> {
        let mut tx = begin_auth(&self.pool, &Actor::CONSOLE).await?;
        Ok(store::count_passkeys(&mut tx, domain).await?)
    }
}

pub(crate) async fn commit(tx: secret_db::Transaction<'static, secret_db::Postgres>) -> Result<()> {
    Ok(tx.commit().await.map_err(DbError::from)?)
}

/// Decides what a new sign-up becomes, or refuses it.
async fn admit(
    tx: &mut PgConnection,
    policy: &SignUpPolicy,
    setup_code_hash: Option<&[u8]>,
) -> Result<(Role, UserStatus)> {
    if users::count(tx, None).await? == 0 {
        let hash = setup_code_hash.ok_or(AuthError::SetupCodeRequired)?;
        if !store::setup_code_matches(tx, hash).await? {
            return Err(AuthError::BadSetupCode);
        }
        return Ok((Role::Admin, UserStatus::Active));
    }
    if !policy.open || users::count(tx, Some(UserStatus::Pending)).await? >= policy.max_pending {
        return Err(AuthError::SignUpsClosed);
    }
    Ok((Role::User, UserStatus::Pending))
}

fn unique(error: DbError, otherwise: AuthError) -> AuthError {
    if error.is_unique_violation() {
        otherwise
    } else {
        error.into()
    }
}

async fn new_session(tx: &mut PgConnection, user_id: Uuid, client: &str) -> Result<String> {
    let token = codes::new_token(codes::SESSION_PREFIX);
    let client: String = client
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    store::insert_session(tx, user_id, &codes::hash(&token), &client).await?;
    Ok(token)
}

async fn replace_recovery_codes(tx: &mut PgConnection, user_id: Uuid) -> Result<Vec<String>> {
    store::delete_recovery_codes(tx, user_id).await?;
    let mut new = Vec::with_capacity(RECOVERY_CODES);
    for _ in 0..RECOVERY_CODES {
        let code = codes::new_code();
        store::add_recovery_code(tx, user_id, &codes::hash_code(&code)).await?;
        new.push(code);
    }
    Ok(new)
}

/// A first name for a passkey, which people can change.
fn describe_client(client: &str) -> &'static str {
    const KNOWN: [(&str, &str); 6] = [
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android device"),
        ("Mac", "Mac"),
        ("Windows", "Windows PC"),
        ("Linux", "Linux computer"),
    ];
    KNOWN
        .iter()
        .find(|(needle, _)| client.contains(needle))
        .map_or("Passkey", |(_, name)| name)
}
