use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use twilight_http::error::ErrorType;
use twilight_http::Client;
use twilight_model::id::{marker::UserMarker, Id};

use super::config::ShellConfig;
use super::notices::{NoticeBoard, NoticeLevel};
use super::registry::BotRegistry;

const WINDOW: Duration = Duration::from_secs(60);
const INVALID_THRESHOLD: u32 = 150;
const COOLDOWN: Duration = Duration::from_secs(60);
const MAX_TOTAL_ATTEMPTS: usize = 3; // 1 initial attempt + up to 2 retries

static JITTER_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum ShellHttpError {
    UnknownBot(Id<UserMarker>),
    CircuitOpen {
        bot_id: Id<UserMarker>,
        retry_after_secs: u64,
    },
    Twilight(twilight_http::Error),
}

impl fmt::Display for ShellHttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBot(bot_id) => write!(f, "bot {bot_id} is not registered in shell"),
            Self::CircuitOpen {
                bot_id,
                retry_after_secs,
            } => write!(
                f,
                "anti-ban circuit breaker open for bot {bot_id}; retry after {retry_after_secs}s"
            ),
            Self::Twilight(err) => write!(f, "discord REST error: {err}"),
        }
    }
}

impl std::error::Error for ShellHttpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Twilight(err) => Some(err),
            Self::UnknownBot(_) | Self::CircuitOpen { .. } => None,
        }
    }
}

impl From<twilight_http::Error> for ShellHttpError {
    fn from(value: twilight_http::Error) -> Self {
        Self::Twilight(value)
    }
}

#[derive(Debug, Default)]
struct BreakerState {
    timestamps: VecDeque<Instant>,
    open_until: Option<Instant>,
    half_open_in_flight: bool,
}

impl BreakerState {
    fn try_acquire_at(&mut self, now: Instant) -> Result<bool, u64> {
        if let Some(until) = self.open_until {
            if now < until {
                return Err(until.duration_since(now).as_secs().max(1));
            }
            // Cooldown elapsed: allow a single half-open probe request.
            self.open_until = None;
            self.timestamps.clear();
            self.half_open_in_flight = true;
            return Ok(true);
        }

        if self.half_open_in_flight {
            return Err(1);
        }

        Ok(false)
    }

    fn record_invalid_at(&mut self, now: Instant, is_probe: bool) -> Option<u32> {
        if is_probe {
            self.half_open_in_flight = false;
            self.open_until = Some(now + COOLDOWN);
            self.timestamps.clear();
            return Some(1);
        }

        if let Some(until) = self.open_until {
            if now < until {
                return None;
            }
            self.open_until = None;
            self.timestamps.clear();
        }

        let cutoff = now.checked_sub(WINDOW);
        while let Some(&front) = self.timestamps.front() {
            if cutoff.is_some_and(|c| front <= c) {
                self.timestamps.pop_front();
            } else {
                break;
            }
        }

        self.timestamps.push_back(now);
        if self.timestamps.len() >= INVALID_THRESHOLD as usize {
            let count = self.timestamps.len() as u32;
            self.open_until = Some(now + COOLDOWN);
            self.timestamps.clear();
            Some(count)
        } else {
            None
        }
    }

    fn finish_probe(&mut self) {
        self.half_open_in_flight = false;
    }
}

struct ProbeGuard {
    breaker: Arc<CircuitBreaker>,
    active: bool,
}

impl ProbeGuard {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        if self.active {
            let mut guard = self.breaker.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.finish_probe();
        }
    }
}

/// Sliding-window invalid-request guard with half-open probing, scoped per outbound IP / proxy
/// origin to help prevent Discord 10k/10m IP bans (401/403/429; excludes 404).
#[derive(Debug, Default)]
struct CircuitBreaker {
    state: Mutex<BreakerState>,
}

impl CircuitBreaker {
    fn try_acquire(&self) -> Result<bool, u64> {
        self.try_acquire_at(Instant::now())
    }

    fn try_acquire_at(&self, now: Instant) -> Result<bool, u64> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.try_acquire_at(now)
    }

    fn record_invalid(
        &self,
        bot_id: Id<UserMarker>,
        scope_label: &str,
        status: u16,
        is_probe: bool,
        notices: &NoticeBoard,
    ) {
        self.record_invalid_at(
            Instant::now(),
            bot_id,
            scope_label,
            status,
            is_probe,
            notices,
        );
    }

    fn record_invalid_at(
        &self,
        now: Instant,
        bot_id: Id<UserMarker>,
        scope_label: &str,
        status: u16,
        is_probe: bool,
        notices: &NoticeBoard,
    ) {
        let trip_count = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.record_invalid_at(now, is_probe)
        };

        // Emit outside lock so notice formatting/stderr never blocks breaker state.
        if let Some(count) = trip_count {
            let detail = if is_probe {
                format!(
                    "Half-open recovery probe for outbound scope '{scope_label}' (bot={bot_id}, status={status}) failed; REST calls paused for another {}s.",
                    COOLDOWN.as_secs()
                )
            } else {
                format!(
                    "Outbound scope '{scope_label}' (last bot={bot_id}, last status={status}) hit {count} invalid Discord REST responses (401/403/429) in {}s; REST calls paused for {}s.",
                    WINDOW.as_secs(),
                    COOLDOWN.as_secs()
                )
            };
            notices.emit(
                "shell::rest",
                NoticeLevel::Critical,
                format!("Anti-Ban Circuit Breaker Tripped ({scope_label})"),
                detail,
                "Check bot tokens, channel/role permissions, and global rate limits to prevent a Discord 10k/10m IP ban.",
            );
        }
    }
}

fn retry_backoff_with_jitter(attempt: usize) -> Duration {
    let base_ms = 250_u64.saturating_mul(attempt as u64 + 1);
    let seq = JITTER_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    // SplitMix64 finalizer for low-correlation jitter across concurrent retries.
    let mut z = seq.wrapping_add(nanos).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let jitter_ms = z % 100;
    Duration::from_millis(base_ms + jitter_ms)
}

fn parse_twilight_proxy(raw: &str) -> Result<(String, bool), String> {
    let validated = super::config::validate_proxy_url("DISCORD_REST_PROXY_URL", raw.to_owned())
        .map_err(|err| err.to_string())?;
    if let Some(h) = validated.strip_prefix("http://") {
        Ok((h.to_owned(), true))
    } else if let Some(h) = validated.strip_prefix("https://") {
        Ok((h.to_owned(), false))
    } else {
        Err("proxy URL must start with http:// or https://".to_owned())
    }
}

fn normalize_proxy_scope_key(host: &str, use_http: bool) -> String {
    let lower = host.to_ascii_lowercase();
    let default_port = if use_http { ":80" } else { ":443" };
    let normalized_host = if lower.starts_with('[') {
        if let Some(stripped) = lower.strip_suffix(default_port) {
            if stripped.ends_with(']') {
                stripped
            } else {
                lower.as_str()
            }
        } else {
            lower.as_str()
        }
    } else {
        lower.strip_suffix(default_port).unwrap_or(lower.as_str())
    };
    format!(
        "proxy:{}:{normalized_host}",
        if use_http { "http" } else { "https" }
    )
}

fn is_loopback_proxy_host(host: &str) -> bool {
    let bare = if let Some(stripped) = host.strip_prefix('[') {
        stripped.split(']').next().unwrap_or(host)
    } else {
        host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host)
    };
    if bare.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match bare.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

#[derive(Clone)]
struct BotRestEntry {
    client: Arc<Client>,
    breaker: Arc<CircuitBreaker>,
    scope_label: Arc<str>,
}

#[derive(Clone, Default)]
pub struct RestPool {
    entries: Arc<HashMap<Id<UserMarker>, BotRestEntry>>,
    notices: NoticeBoard,
}

impl RestPool {
    pub fn from_registry(
        registry: &BotRegistry,
        config: &ShellConfig,
        notices: &NoticeBoard,
    ) -> Self {
        let mut map = HashMap::with_capacity(registry.bots().len());
        let mut breakers_by_scope: HashMap<String, Arc<CircuitBreaker>> = HashMap::new();

        for (bot_id, cfg) in registry.bots() {
            let (client, scope_key) = if let Some(proxy_url) = config.rest_proxy_for(*bot_id) {
                let (host, use_http) = match parse_twilight_proxy(proxy_url) {
                    Ok(parsed) => parsed,
                    Err(reason) => {
                        notices.emit(
                            "shell::rest",
                            NoticeLevel::Critical,
                            format!("Invalid REST Proxy URL (Bot {bot_id})"),
                            format!(
                                "Refusing to initialize REST client for bot {bot_id} with invalid proxy URL: {reason}"
                            ),
                            "Fix DISCORD_REST_PROXY_URL / DISCORD_REST_PROXY_URL_<BOT_ID> to strictly http(s)://host[:port] and restart.",
                        );
                        continue;
                    }
                };

                if use_http && !is_loopback_proxy_host(&host) {
                    tracing::warn!(
                        %bot_id,
                        proxy = %host,
                        "REST proxy uses plaintext http:// on a non-loopback host; ensure traffic runs over WireGuard/mTLS/private encrypted network"
                    );
                }

                tracing::info!(
                    %bot_id,
                    proxy = %host,
                    use_http,
                    "Configured REST proxy for bot (local ratelimiter delegated to proxy)"
                );
                let client = Arc::new(
                    Client::builder()
                        .token(cfg.token.clone())
                        .proxy(host.clone(), use_http)
                        .ratelimiter(None)
                        .build(),
                );
                let key = normalize_proxy_scope_key(&host, use_http);
                (client, key)
            } else {
                (
                    Arc::new(Client::new(cfg.token.clone())),
                    "direct".to_owned(),
                )
            };

            let breaker = breakers_by_scope
                .entry(scope_key.clone())
                .or_insert_with(|| Arc::new(CircuitBreaker::default()))
                .clone();

            map.insert(
                *bot_id,
                BotRestEntry {
                    client,
                    breaker,
                    scope_label: Arc::from(scope_key),
                },
            );
        }

        Self {
            entries: Arc::new(map),
            notices: notices.clone(),
        }
    }

    pub fn http(&self, bot_id: Id<UserMarker>) -> Option<Arc<Client>> {
        self.entries.get(&bot_id).map(|e| Arc::clone(&e.client))
    }

    /// Executes a Twilight REST operation once (no automatic retries), enforcing the shared-IP
    /// invalid-request circuit breaker. Safe for non-idempotent `POST` calls like `create_message`.
    ///
    /// Note: `429` responses are normally retried internally by Twilight's ratelimiter and only
    /// reach the breaker when surfaced (e.g., via proxy or exhausted retries).
    pub async fn execute<F, Fut, T>(
        &self,
        bot_id: Id<UserMarker>,
        op: F,
    ) -> Result<T, ShellHttpError>
    where
        F: FnMut(Arc<Client>) -> Fut,
        Fut: Future<Output = Result<T, twilight_http::Error>>,
    {
        self.execute_inner(bot_id, 1, op).await
    }

    /// Executes an **idempotent** Twilight REST operation (e.g., `GET`, `PUT`, `DELETE`) with up
    /// to 3 total attempts (1 initial + 2 retries with jitter on transient 5xx/timeouts) and
    /// shared-IP invalid-request circuit breaking.
    pub async fn execute_idempotent<F, Fut, T>(
        &self,
        bot_id: Id<UserMarker>,
        op: F,
    ) -> Result<T, ShellHttpError>
    where
        F: FnMut(Arc<Client>) -> Fut,
        Fut: Future<Output = Result<T, twilight_http::Error>>,
    {
        self.execute_inner(bot_id, MAX_TOTAL_ATTEMPTS, op).await
    }

    async fn execute_inner<F, Fut, T>(
        &self,
        bot_id: Id<UserMarker>,
        max_attempts: usize,
        mut op: F,
    ) -> Result<T, ShellHttpError>
    where
        F: FnMut(Arc<Client>) -> Fut,
        Fut: Future<Output = Result<T, twilight_http::Error>>,
    {
        let entry = self
            .entries
            .get(&bot_id)
            .ok_or(ShellHttpError::UnknownBot(bot_id))?;

        let is_probe = match entry.breaker.try_acquire() {
            Ok(probe) => probe,
            Err(retry_after_secs) => {
                return Err(ShellHttpError::CircuitOpen {
                    bot_id,
                    retry_after_secs,
                });
            }
        };
        let mut probe_guard = if is_probe {
            Some(ProbeGuard {
                breaker: Arc::clone(&entry.breaker),
                active: true,
            })
        } else {
            None
        };

        let max_attempts = max_attempts.max(1);
        for attempt in 0..max_attempts {
            match op(Arc::clone(&entry.client)).await {
                Ok(val) => return Ok(val),
                Err(err) => {
                    let retryable = match err.kind() {
                        ErrorType::Response { status, .. } => {
                            let code = status.get();
                            if matches!(code, 401 | 403 | 429) {
                                if let Some(guard) = probe_guard.as_mut() {
                                    guard.disarm();
                                }
                                entry.breaker.record_invalid(
                                    bot_id,
                                    &entry.scope_label,
                                    code,
                                    is_probe,
                                    &self.notices,
                                );
                                false
                            } else {
                                code >= 500
                            }
                        }
                        ErrorType::RequestTimedOut | ErrorType::RequestCanceled => true,
                        ErrorType::Unauthorized => {
                            // Local refusal after an earlier 401; no HTTP request was sent,
                            // so do not double-count against the IP invalid-request breaker.
                            tracing::error!(
                                %bot_id,
                                "Bot token rejected earlier (Unauthorized); Twilight disabled client"
                            );
                            false
                        }
                        _ => false,
                    };

                    if retryable && attempt + 1 < max_attempts {
                        let backoff = retry_backoff_with_jitter(attempt);
                        tracing::warn!(
                            %bot_id,
                            attempt = attempt + 1,
                            backoff_ms = backoff.as_millis(),
                            error = %err,
                            "Transient Discord REST error; retrying"
                        );
                        tokio::time::sleep(backoff).await;
                        continue;
                    }

                    return Err(ShellHttpError::Twilight(err));
                }
            }
        }

        unreachable!("retry loop always returns on final attempt")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_twilight_proxy_scheme_strictly() {
        assert_eq!(
            parse_twilight_proxy("http://10.0.0.5:3000/").unwrap(),
            ("10.0.0.5:3000".to_owned(), true)
        );
        assert_eq!(
            parse_twilight_proxy("https://proxy.internal:8443").unwrap(),
            ("proxy.internal:8443".to_owned(), false)
        );
        assert!(parse_twilight_proxy("htps://proxy.internal:8443").is_err());
        assert!(parse_twilight_proxy("http://").is_err());
        assert!(parse_twilight_proxy("http://host/api").is_err());
        assert_eq!(
            parse_twilight_proxy("HTTP://10.0.0.5:3000").unwrap(),
            ("10.0.0.5:3000".to_owned(), true)
        );
        assert!(parse_twilight_proxy("http://host:+3000").is_err());
        assert!(is_loopback_proxy_host("127.0.0.2:3000"));
        assert!(is_loopback_proxy_host("[::ffff:127.0.0.1]:3000"));
        assert!(!is_loopback_proxy_host("10.0.0.5:3000"));
    }

    #[test]
    fn circuit_breaker_trips_at_threshold_and_emits_notice() {
        let breaker = CircuitBreaker::default();
        let notices = NoticeBoard::new();
        let bot_id = Id::new(42);
        let t0 = Instant::now();

        for _ in 0..(INVALID_THRESHOLD - 1) {
            breaker.record_invalid_at(t0, bot_id, "direct", 403, false, &notices);
            assert!(breaker.try_acquire_at(t0).is_ok());
        }

        breaker.record_invalid_at(t0, bot_id, "direct", 403, false, &notices);
        assert!(breaker.try_acquire_at(t0).is_err());
        assert_eq!(notices.list().len(), 1);
        assert_eq!(notices.list()[0].level, NoticeLevel::Critical);
    }

    #[test]
    fn circuit_breaker_sliding_window_catches_boundary_bursts_and_half_open_probe() {
        let breaker = CircuitBreaker::default();
        let notices = NoticeBoard::new();
        let bot_id = Id::new(7);
        let t0 = Instant::now();

        // 149 invalid responses near end of first minute (t0 + 59s).
        let t_burst = t0 + Duration::from_secs(59);
        for _ in 0..(INVALID_THRESHOLD - 1) {
            breaker.record_invalid_at(t_burst, bot_id, "direct", 403, false, &notices);
        }
        assert!(breaker.try_acquire_at(t_burst).is_ok());

        // 1 more at t0 + 61s is within 60s of t_burst -> MUST trip.
        let t_next = t0 + Duration::from_secs(61);
        breaker.record_invalid_at(t_next, bot_id, "direct", 403, false, &notices);
        assert!(breaker.try_acquire_at(t_next).is_err());

        // After cooldown, only ONE probe is allowed; concurrent callers are blocked.
        let t_after = t_next + COOLDOWN + Duration::from_secs(1);
        assert_eq!(breaker.try_acquire_at(t_after), Ok(true));
        assert_eq!(breaker.try_acquire_at(t_after), Err(1));

        // Failing probe immediately re-opens cooldown.
        breaker.record_invalid_at(t_after, bot_id, "direct", 401, true, &notices);
        assert!(breaker.try_acquire_at(t_after).is_err());

        // Next cooldown expiry: successful probe (guard drop) closes breaker.
        let t_recover = t_after + COOLDOWN + Duration::from_secs(1);
        assert_eq!(breaker.try_acquire_at(t_recover), Ok(true));
        breaker.state.lock().unwrap().finish_probe();
        assert_eq!(breaker.try_acquire_at(t_recover), Ok(false));
    }

    #[test]
    fn proxy_scope_key_normalizes_case_and_default_ports() {
        assert_eq!(
            normalize_proxy_scope_key("Proxy.Internal:80", true),
            normalize_proxy_scope_key("proxy.internal", true)
        );
        assert_eq!(
            normalize_proxy_scope_key("Proxy.Internal:443", false),
            normalize_proxy_scope_key("proxy.internal", false)
        );
        assert_eq!(
            normalize_proxy_scope_key("[::1]:443", false),
            normalize_proxy_scope_key("[::1]", false)
        );
        assert_ne!(
            normalize_proxy_scope_key("proxy.internal:8080", true),
            normalize_proxy_scope_key("proxy.internal", true)
        );
    }
}
