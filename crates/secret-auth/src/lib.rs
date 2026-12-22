//! Who people are and what they may do: passkeys, sessions, API tokens,
//! recovery, and user management.

mod admin;
mod ceremonies;
mod codes;
mod service;
#[cfg(feature = "test-support")]
pub mod testing;

pub use admin::StatusChange;
pub use service::{
    AuthError, AuthService, Credential, Identity, NewApiToken, SetupCode, SignIn, SignUp,
};
pub use webauthn_rs::prelude::{
    CreationChallengeResponse, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse,
};
