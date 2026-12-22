//! Rate limits per client address, counted in one-minute windows.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use secret_settings::{SettingsError, SettingsService, keys};

use crate::AppState;
use crate::error::ApiError;

const WINDOW: Duration = Duration::from_secs(60);
/// Settings are read from the database this often, not on every request.
const REFRESH: Duration = Duration::from_secs(2);

#[derive(Clone)]
struct Config {
    requests: i64,
    attempts: i64,
    ip_header: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Class {
    Request,
    /// Sign-up, sign-in, recovery, and passwords of shares.
    Attempt,
}

struct Counts {
    started: Instant,
    by_client: HashMap<(Class, IpAddr), i64>,
}

#[derive(Default)]
pub struct Limiter {
    config: Mutex<Option<(Instant, Config)>>,
    counts: Mutex<Option<Counts>>,
}

impl Limiter {
    async fn config(&self, settings: &SettingsService) -> Result<Config, SettingsError> {
        let cached = self.config.lock().expect("not poisoned").clone();
        if let Some((read, config)) = &cached
            && read.elapsed() < REFRESH
        {
            return Ok(config.clone());
        }
        match read_config(settings).await {
            Ok(config) => {
                let fresh = Some((Instant::now(), config.clone()));
                *self.config.lock().expect("not poisoned") = fresh;
                Ok(config)
            }
            // Keep the last known limits while the database is away.
            Err(error) => cached.map(|(_, config)| config).ok_or(error),
        }
    }

    /// Counts a request. If it is over the limit, returns the wait in seconds.
    fn count(&self, class: Class, client: IpAddr, limit: i64) -> Result<(), u64> {
        let mut counts = self.counts.lock().expect("not poisoned");
        // Starting each window from empty also bounds memory.
        let counts = match &mut *counts {
            Some(counts) if counts.started.elapsed() < WINDOW => counts,
            expired => expired.insert(Counts {
                started: Instant::now(),
                by_client: HashMap::new(),
            }),
        };
        let count = counts.by_client.entry((class, client)).or_default();
        *count += 1;
        if *count > limit {
            let left = WINDOW.saturating_sub(counts.started.elapsed());
            return Err(left.as_secs() + 1);
        }
        Ok(())
    }
}

async fn read_config(settings: &SettingsService) -> Result<Config, SettingsError> {
    let int = async |key| {
        let value = settings.system(key).await?;
        Ok::<_, SettingsError>(value.as_i64().expect("validated as an integer"))
    };
    let header = settings.system(keys::CLIENT_IP_HEADER).await?;
    Ok(Config {
        requests: int(keys::REQUESTS_PER_MINUTE).await?,
        attempts: int(keys::ATTEMPTS_PER_MINUTE).await?,
        ip_header: header.as_str().filter(|h| *h != "none").map(str::to_owned),
    })
}

/// The visitor's address. A forwarding header is only believed from a proxy on
/// this machine; anyone else could put anything in it.
fn client_ip(request: &Request, config: &Config) -> IpAddr {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |info| info.0.ip());
    let forwarded = config
        .ip_header
        .as_deref()
        .filter(|_| peer.to_canonical().is_loopback())
        .and_then(|name| request.headers().get(name)?.to_str().ok()?.parse().ok());
    match forwarded.unwrap_or(peer).to_canonical() {
        // One home or phone usually has a whole /64 to pick addresses from.
        IpAddr::V6(ip) => Ipv6Addr::from_bits(ip.to_bits() & !u128::from(u64::MAX)).into(),
        ip => ip,
    }
}

pub async fn enforce(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    // Monitors must not be turned away, and must work without a database.
    if path == "/health" || path.starts_with("/health/") {
        return next.run(request).await;
    }
    let config = match state.limiter.config(&state.settings).await {
        Ok(config) => config,
        Err(error) => return ApiError::from(error).into_response(),
    };
    let ip = client_ip(&request, &config);
    let is_attempt = request.method() == Method::POST
        && (path.starts_with("/v1/auth/") || path.starts_with(secret_tools::shares::PATH));
    let mut result = state.limiter.count(Class::Request, ip, config.requests);
    if is_attempt && result.is_ok() {
        result = state.limiter.count(Class::Attempt, ip, config.attempts);
    }
    match result {
        Ok(()) => next.run(request).await,
        Err(seconds) => {
            let mut response = ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                format!("Too many requests. Try again in {seconds} seconds."),
            )
            .into_response();
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
            response
        }
    }
}
