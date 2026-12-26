use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use secret_auth::AuthError;
use secret_core::CoreError;
use secret_db::DbError;
use secret_files::FileError;
use secret_memory::MemoryError;
use secret_models::ModelServiceError;
use secret_settings::SettingsError;
use serde::Serialize;
use utoipa::ToSchema;

/// Every error response has this shape: `{"error": {"code", "message"}}`.
#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorDetail {
    /// Stable, for programs.
    code: &'static str,
    /// For people. May change.
    message: String,
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    detail: ErrorDetail,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        ApiError {
            status,
            detail: ErrorDetail {
                code,
                message: message.into(),
            },
        }
    }

    pub fn message(&self) -> &str {
        &self.detail.message
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request", message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(ErrorBody { error: self.detail })).into_response()
    }
}

impl From<DbError> for ApiError {
    fn from(error: DbError) -> Self {
        // The cause may contain internal details, so it only goes to the log.
        tracing::error!(%error, "database error");
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Something went wrong. Details are in the server log.",
        )
    }
}

impl From<SettingsError> for ApiError {
    fn from(error: SettingsError) -> Self {
        use SettingsError::*;
        let (status, code) = match error {
            Db(error) => return error.into(),
            UnknownSetting(_) | UnknownChange => (StatusCode::NOT_FOUND, "not_found"),
            Invalid { .. } => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_value"),
            WrongScope { .. } => (StatusCode::UNPROCESSABLE_ENTITY, "wrong_scope"),
            NotPermitted(_) | NotOwner => (StatusCode::FORBIDDEN, "forbidden"),
            ConfirmationRequired(_) => (StatusCode::CONFLICT, "confirmation_required"),
            NotLatest => (StatusCode::CONFLICT, "not_latest_change"),
        };
        ApiError::new(status, code, error.to_string())
    }
}

impl From<AuthError> for ApiError {
    fn from(error: AuthError) -> Self {
        use AuthError::*;
        let (status, code) = match error {
            Db(error) => return error.into(),
            Settings(error) => return error.into(),
            Misconfigured(_) => {
                tracing::error!(%error, "passkeys are misconfigured");
                return ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "misconfigured",
                    "Sign-in is not set up correctly. Details are in the server log.",
                );
            }
            Invalid(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_value"),
            Unauthenticated => (StatusCode::UNAUTHORIZED, "unauthenticated"),
            PasskeyRejected => (StatusCode::UNAUTHORIZED, "passkey_rejected"),
            BadRecoveryCode => (StatusCode::UNAUTHORIZED, "bad_recovery_code"),
            SignUpsClosed => (StatusCode::FORBIDDEN, "sign_ups_closed"),
            SetupCodeRequired => (StatusCode::FORBIDDEN, "setup_code_required"),
            BadSetupCode => (StatusCode::FORBIDDEN, "bad_setup_code"),
            AccountPending => (StatusCode::FORBIDDEN, "account_pending"),
            AccountDisabled(_) => (StatusCode::FORBIDDEN, "account_disabled"),
            NotPermitted(_) | OwnAccount => (StatusCode::FORBIDDEN, "forbidden"),
            NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            HandleTaken => (StatusCode::CONFLICT, "handle_taken"),
            PasskeyTaken => (StatusCode::CONFLICT, "passkey_taken"),
            LastAdmin => (StatusCode::CONFLICT, "last_admin"),
            LastPasskey => (StatusCode::CONFLICT, "last_passkey"),
            WrongStatus { .. } => (StatusCode::CONFLICT, "wrong_status"),
            ConfirmationRequired => (StatusCode::CONFLICT, "confirmation_required"),
            CeremonyExpired => (StatusCode::GONE, "expired"),
            Busy => (StatusCode::SERVICE_UNAVAILABLE, "busy"),
        };
        ApiError::new(status, code, error.to_string())
    }
}

impl From<ModelServiceError> for ApiError {
    fn from(error: ModelServiceError) -> Self {
        use ModelServiceError::*;
        let (status, code) = match error {
            Db(error) => return error.into(),
            Settings(error) => return error.into(),
            Invalid(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_value"),
            NotPermitted(_) => (StatusCode::FORBIDDEN, "forbidden"),
            NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            NameTaken => (StatusCode::CONFLICT, "name_taken"),
            KeyNeeded => (StatusCode::CONFLICT, "api_key_needed"),
            NoModel(_) => (StatusCode::CONFLICT, "no_model"),
            Model(_) => (StatusCode::BAD_GATEWAY, "model_server"),
            Vault(_) => {
                tracing::error!(%error, "stored credentials cannot be used");
                (StatusCode::SERVICE_UNAVAILABLE, "credentials_unavailable")
            }
        };
        ApiError::new(status, code, error.to_string())
    }
}

impl From<CoreError> for ApiError {
    fn from(error: CoreError) -> Self {
        use CoreError::*;
        let (status, code) = match error {
            Db(error) => return error.into(),
            Settings(error) => return error.into(),
            Models(error) => return error.into(),
            Memory(error) => return error.into(),
            Invalid(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_value"),
            NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            Busy => (StatusCode::CONFLICT, "chat_busy"),
            Decided => (StatusCode::CONFLICT, "already_decided"),
            Exec(_) => (StatusCode::SERVICE_UNAVAILABLE, "sandbox_unavailable"),
            Push(_) => (StatusCode::BAD_GATEWAY, "push_refused"),
            Tool => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
            KeyReused => (StatusCode::CONFLICT, "idempotency_key_reused"),
            EventsGone => (StatusCode::GONE, "events_gone"),
        };
        ApiError::new(status, code, error.to_string())
    }
}

impl From<FileError> for ApiError {
    fn from(error: FileError) -> Self {
        use FileError::*;
        let (status, code) = match error {
            Db(error) => return error.into(),
            Settings(error) => return error.into(),
            NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            Invalid(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_value"),
            TooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "file_too_large"),
            Full(_) => (StatusCode::INSUFFICIENT_STORAGE, "storage_full"),
            Interrupted => (StatusCode::BAD_REQUEST, "upload_interrupted"),
            Io(_) => {
                tracing::error!(%error, "file storage failed");
                return ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "The file storage failed. Details are in the server log.",
                );
            }
        };
        ApiError::new(status, code, error.to_string())
    }
}

impl From<MemoryError> for ApiError {
    fn from(error: MemoryError) -> Self {
        use MemoryError::*;
        let (status, code) = match error {
            Db(error) => return error.into(),
            Settings(error) => return error.into(),
            Models(error) => return error.into(),
            Invalid(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_value"),
            CoreTooLong { .. } => (StatusCode::UNPROCESSABLE_ENTITY, "core_memory_too_long"),
            NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            NameTaken => (StatusCode::CONFLICT, "name_taken"),
            HasChats => (StatusCode::CONFLICT, "profile_has_chats"),
        };
        ApiError::new(status, code, error.to_string())
    }
}

macro_rules! from_rejection {
    ($($rejection:ty),*) => {$(
        impl From<$rejection> for ApiError {
            fn from(rejection: $rejection) -> Self {
                ApiError::new(rejection.status(), "invalid_request", rejection.body_text())
            }
        }
    )*};
}
from_rejection!(JsonRejection, QueryRejection, PathRejection);
