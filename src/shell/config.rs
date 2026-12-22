use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::net::{Ipv6Addr, SocketAddr};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use twilight_model::id::{marker::UserMarker, Id};

const MAX_BROADCAST_CAPACITY: usize = 1_048_576;

pub enum ConfigError {
    MissingEnv(String),
    InvalidValue { key: String, reason: String },
    Io(std::io::Error),
    Dotenv(dotenvy::Error),
}

pub(crate) fn format_dotenv_error(err: &dotenvy::Error) -> String {
    match err {
        dotenvy::Error::LineParse(_, pos) => {
            format!("syntax error at byte {pos} (line content redacted)")
        }
        dotenvy::Error::Io(io) => format!("I/O error: {io}"),
        dotenvy::Error::EnvVar(_) => "environment variable lookup error".to_owned(),
        _ => "parse error (details redacted)".to_owned(),
    }
}

impl fmt::Debug for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEnv(key) => f.debug_tuple("MissingEnv").field(key).finish(),
            Self::InvalidValue { key, reason } => f
                .debug_struct("InvalidValue")
                .field("key", key)
                .field("reason", reason)
                .finish(),
            Self::Io(err) => f.debug_tuple("Io").field(err).finish(),
            Self::Dotenv(err) => match err {
                dotenvy::Error::LineParse(_, pos) => f
                    .debug_tuple("Dotenv")
                    .field(&format_args!("LineParse(<redacted>, {pos})"))
                    .finish(),
                dotenvy::Error::Io(io) => f.debug_tuple("Dotenv").field(io).finish(),
                dotenvy::Error::EnvVar(_) => f
                    .debug_tuple("Dotenv")
                    .field(&format_args!("EnvVar(<redacted>)"))
                    .finish(),
                _ => f
                    .debug_tuple("Dotenv")
                    .field(&format_args!("<redacted>"))
                    .finish(),
            },
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEnv(key) => write!(f, "missing required env variable: {key}"),
            Self::InvalidValue { key, reason } => {
                write!(f, "invalid env variable '{key}': {reason}")
            }
            Self::Io(err) => write!(f, "config I/O error: {err}"),
            Self::Dotenv(err) => write!(f, "dotenv {}", format_dotenv_error(err)),
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Dotenv(dotenvy::Error::Io(io)) => Some(io),
            Self::Dotenv(_) | Self::MissingEnv(_) | Self::InvalidValue { .. } => None,
        }
    }
}

impl From<std::io::Error> for ConfigError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<dotenvy::Error> for ConfigError {
    fn from(value: dotenvy::Error) -> Self {
        Self::Dotenv(value)
    }
}

/// Optional shard range slice assigned to this shell instance (`SHARDS` / `SHARDS_<BOT_ID>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShardSlice {
    /// Run all recommended shards on this node (explicit override for global `SHARDS`).
    All,
    /// Disable Gateway shards on this node (REST / API worker only).
    None,
    /// Run shards `start..end` (half-open), optionally overriding total shard count.
    Range {
        start: u32,
        end: u32,
        total: Option<u32>,
    },
}

/// Global infrastructure configuration loaded from environment variables.
#[derive(Clone)]
pub struct ShellConfig {
    pub guild_name: String,
    pub database_url: Option<String>,
    pub pg_max_connections: u32,
    pub extra_pg: BTreeMap<String, (String, u32)>,
    pub redis_url: Option<String>,
    pub extra_redis: BTreeMap<String, String>,
    pub sqlite_path: PathBuf,
    pub extra_sqlite: BTreeMap<String, PathBuf>,
    pub shards: Option<ShardSlice>,
    pub bot_shards: BTreeMap<Id<UserMarker>, ShardSlice>,
    pub rest_proxy_url: Option<String>,
    pub bot_rest_proxies: BTreeMap<Id<UserMarker>, String>,
    pub api_enabled: bool,
    pub api_bind: SocketAddr,
    pub api_secret: Option<String>,
    pub cors_origins: Vec<String>,
    pub modules_dir: Option<PathBuf>,
    pub broadcast_capacity: usize,
}

impl fmt::Debug for ShellConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShellConfig")
            .field("guild_name", &self.guild_name)
            .field(
                "database_url",
                &self.database_url.as_ref().map(|_| "<redacted>"),
            )
            .field("pg_max_connections", &self.pg_max_connections)
            .field("extra_pg_pools", &self.extra_pg.keys().collect::<Vec<_>>())
            .field("redis_url", &self.redis_url.as_ref().map(|_| "<redacted>"))
            .field(
                "extra_redis_pools",
                &self.extra_redis.keys().collect::<Vec<_>>(),
            )
            .field("sqlite_path", &self.sqlite_path)
            .field(
                "extra_sqlite_pools",
                &self.extra_sqlite.keys().collect::<Vec<_>>(),
            )
            .field("shards", &self.shards)
            .field("bot_shards", &self.bot_shards)
            .field("rest_proxy_url", &self.rest_proxy_url)
            .field("bot_rest_proxies", &self.bot_rest_proxies)
            .field("api_enabled", &self.api_enabled)
            .field("api_bind", &self.api_bind)
            .field(
                "api_secret",
                &self.api_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("cors_origins", &self.cors_origins)
            .field("modules_dir", &self.modules_dir)
            .field("broadcast_capacity", &self.broadcast_capacity)
            .finish()
    }
}

impl ShellConfig {
    /// Loads shell-level configuration from process environment variables.
    /// (Root `.env` is loaded once while single-threaded in `main()`.)
    pub fn from_env() -> Result<Self, ConfigError> {
        let guild_name = read_non_empty("GUILD_NAME")?.unwrap_or_else(|| "My Server".to_owned());
        let database_url = read_non_empty("DATABASE_URL")?;
        let raw_pg_max = match read_non_empty("PG_MAX_CONNECTIONS")? {
            Some(v) => v.parse::<u32>().map_err(|e| ConfigError::InvalidValue {
                key: "PG_MAX_CONNECTIONS".into(),
                reason: e.to_string(),
            })?,
            None => 20,
        };
        let pg_max_connections = raw_pg_max.clamp(1, 200);
        if pg_max_connections != raw_pg_max {
            tracing::warn!(
                configured = raw_pg_max,
                clamped = pg_max_connections,
                "PG_MAX_CONNECTIONS out of range 1..=200; clamping"
            );
        }

        let redis_url = read_non_empty("REDIS_URL")?;
        let sqlite_path = read_non_empty("SQLITE_PATH")?
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("./data/shell.db"));

        let shards = match read_non_empty("SHARDS")? {
            Some(raw) => parse_shard_slice_opt("SHARDS", &raw)?,
            None => None,
        };

        let rest_proxy_url = match read_non_empty("DISCORD_REST_PROXY_URL")? {
            Some(raw) => Some(validate_proxy_url("DISCORD_REST_PROXY_URL", raw)?),
            None => None,
        };

        let mut pg_urls: BTreeMap<String, String> = BTreeMap::new();
        let mut pg_max_overrides: HashMap<String, u32> = HashMap::new();
        let mut extra_redis = BTreeMap::new();
        let mut extra_sqlite = BTreeMap::new();
        let mut bot_shards = BTreeMap::new();
        let mut bot_rest_proxies = BTreeMap::new();

        for (raw_key, raw_val) in std::env::vars_os() {
            let Ok(key) = raw_key.into_string() else {
                continue;
            };

            let is_relevant = key.starts_with("DATABASE_URL_")
                || key.starts_with("PG_MAX_CONNECTIONS_")
                || key.starts_with("REDIS_URL_")
                || key.starts_with("SQLITE_PATH_")
                || key.starts_with("SHARDS_")
                || key.starts_with("DISCORD_REST_PROXY_URL_");
            if !is_relevant {
                continue;
            }

            let val_str = raw_val
                .into_string()
                .map_err(|_| ConfigError::InvalidValue {
                    key: key.clone(),
                    reason: "value must be valid UTF-8".to_owned(),
                })?;
            let val = val_str.trim().to_owned();
            if val.is_empty() {
                continue;
            }

            if let Some(raw_name) = key.strip_prefix("DATABASE_URL_") {
                let name = normalize_pool_name(&key, raw_name)?;
                if pg_urls.contains_key(&name) {
                    return Err(ConfigError::InvalidValue {
                        key,
                        reason: format!("duplicate normalized PostgreSQL pool name '{name}'"),
                    });
                }
                pg_urls.insert(name, val);
            } else if let Some(raw_name) = key.strip_prefix("PG_MAX_CONNECTIONS_") {
                let name = normalize_pool_name(&key, raw_name)?;
                let max_conns = val
                    .parse::<u32>()
                    .map_err(|e| ConfigError::InvalidValue {
                        key: key.clone(),
                        reason: e.to_string(),
                    })?
                    .clamp(1, 200);
                if pg_max_overrides.insert(name.clone(), max_conns).is_some() {
                    return Err(ConfigError::InvalidValue {
                        key,
                        reason: format!("duplicate normalized PG_MAX_CONNECTIONS name '{name}'"),
                    });
                }
            } else if let Some(raw_name) = key.strip_prefix("REDIS_URL_") {
                let name = normalize_pool_name(&key, raw_name)?;
                if extra_redis.contains_key(&name) {
                    return Err(ConfigError::InvalidValue {
                        key,
                        reason: format!("duplicate normalized Redis pool name '{name}'"),
                    });
                }
                extra_redis.insert(name, val);
            } else if let Some(raw_name) = key.strip_prefix("SQLITE_PATH_") {
                let name = normalize_pool_name(&key, raw_name)?;
                if extra_sqlite.contains_key(&name) {
                    return Err(ConfigError::InvalidValue {
                        key,
                        reason: format!("duplicate normalized SQLite pool name '{name}'"),
                    });
                }
                extra_sqlite.insert(name, PathBuf::from(val));
            } else if let Some(raw_bot_id) = key.strip_prefix("SHARDS_") {
                let bot_id = parse_bot_id_suffix(&key, raw_bot_id)?;
                if let Some(slice) = parse_shard_slice_opt(&key, &val)? {
                    bot_shards.insert(bot_id, slice);
                }
            } else if let Some(raw_bot_id) = key.strip_prefix("DISCORD_REST_PROXY_URL_") {
                let bot_id = parse_bot_id_suffix(&key, raw_bot_id)?;
                let clean_url = validate_proxy_url(&key, val)?;
                bot_rest_proxies.insert(bot_id, clean_url);
            }
        }

        for name in pg_max_overrides.keys() {
            if !pg_urls.contains_key(name) {
                tracing::warn!(
                    pool = %name,
                    "PG_MAX_CONNECTIONS override has no matching DATABASE_URL_<NAME>; ignoring"
                );
            }
        }

        let extra_pg = pg_urls
            .into_iter()
            .map(|(name, url)| {
                let max_conns = pg_max_overrides
                    .get(&name)
                    .copied()
                    .unwrap_or(pg_max_connections);
                (name, (url, max_conns))
            })
            .collect();

        let api_enabled = match read_non_empty("API_ENABLED")? {
            Some(v) => v.parse::<bool>().map_err(|e| ConfigError::InvalidValue {
                key: "API_ENABLED".into(),
                reason: e.to_string(),
            })?,
            None => true,
        };

        let api_bind: SocketAddr = read_non_empty("API_BIND")?
            .unwrap_or_else(|| "127.0.0.1:5566".to_owned())
            .parse()
            .map_err(|e: std::net::AddrParseError| ConfigError::InvalidValue {
                key: "API_BIND".into(),
                reason: e.to_string(),
            })?;

        let api_secret = read_non_empty("API_SECRET")?;
        if api_enabled && api_secret.is_none() {
            return Err(ConfigError::MissingEnv(
                "API_SECRET (required when API_ENABLED=true)".into(),
            ));
        }

        let cors_origins = read_non_empty("CORS_ORIGINS")?
            .map(|raw| {
                raw.split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let modules_dir = read_non_empty("MODULES_DIR")?.map(PathBuf::from);

        let raw_broadcast_capacity = match read_non_empty("BROADCAST_CAPACITY")? {
            Some(v) => v.parse::<usize>().map_err(|e| ConfigError::InvalidValue {
                key: "BROADCAST_CAPACITY".into(),
                reason: e.to_string(),
            })?,
            None => 4096,
        };
        let broadcast_capacity = raw_broadcast_capacity.clamp(64, MAX_BROADCAST_CAPACITY);
        if broadcast_capacity != raw_broadcast_capacity {
            tracing::warn!(
                configured = raw_broadcast_capacity,
                clamped = broadcast_capacity,
                "BROADCAST_CAPACITY out of range 64..={MAX_BROADCAST_CAPACITY}; clamping"
            );
        }

        Ok(Self {
            guild_name,
            database_url,
            pg_max_connections,
            extra_pg,
            redis_url,
            extra_redis,
            sqlite_path,
            extra_sqlite,
            shards,
            bot_shards,
            rest_proxy_url,
            bot_rest_proxies,
            api_enabled,
            api_bind,
            api_secret,
            cors_origins,
            modules_dir,
            broadcast_capacity,
        })
    }

    pub fn shard_slice_for(&self, bot_id: Id<UserMarker>) -> Option<ShardSlice> {
        self.bot_shards.get(&bot_id).copied().or(self.shards)
    }

    pub fn rest_proxy_for(&self, bot_id: Id<UserMarker>) -> Option<&str> {
        self.bot_rest_proxies
            .get(&bot_id)
            .map(String::as_str)
            .or(self.rest_proxy_url.as_deref())
    }
}

fn parse_bot_id_suffix(full_key: &str, raw_id: &str) -> Result<Id<UserMarker>, ConfigError> {
    let nz = raw_id
        .trim()
        .parse::<NonZeroU64>()
        .map_err(|e| ConfigError::InvalidValue {
            key: full_key.to_owned(),
            reason: format!("expected numeric BotID suffix: {e}"),
        })?;
    Ok(Id::from(nz))
}

pub(crate) fn validate_proxy_url(key: &str, url: String) -> Result<String, ConfigError> {
    let trimmed = url.trim();
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    let (scheme, authority) = if let Some((s, rest)) = trimmed.split_once("://") {
        (s.to_ascii_lowercase(), rest)
    } else {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "proxy URL must start with http:// or https://".to_owned(),
        });
    };

    if scheme != "http" && scheme != "https" {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "proxy URL must start with http:// or https://".to_owned(),
        });
    }

    if authority.is_empty()
        || authority.contains(['/', '?', '#', '@', '\\'])
        || authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "proxy URL must be strictly 'http(s)://host' or 'http(s)://host:port' (no path, query, fragment, or userinfo)".to_owned(),
        });
    }

    let (host, port_opt) = if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6, after)) = rest.split_once(']') else {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: "unclosed IPv6 bracket in proxy URL".to_owned(),
            });
        };
        if ipv6.parse::<Ipv6Addr>().is_err() {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: format!("invalid IPv6 host '{ipv6}' in proxy URL"),
            });
        }
        if after.is_empty() {
            (ipv6, None)
        } else if let Some(p) = after.strip_prefix(':') {
            (ipv6, Some(p))
        } else {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: "invalid suffix after IPv6 host in proxy URL".to_owned(),
            });
        }
    } else {
        let colon_count = authority.matches(':').count();
        if colon_count > 1 {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: "multiple ':' characters in non-IPv6 proxy URL".to_owned(),
            });
        }
        if let Some((h, p)) = authority.split_once(':') {
            (h, Some(p))
        } else {
            (authority, None)
        }
    };

    if host.is_empty() {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "proxy URL host cannot be empty".to_owned(),
        });
    }

    if let Some(p) = port_opt {
        if p.is_empty()
            || !p.bytes().all(|b| b.is_ascii_digit())
            || p.parse::<u16>().ok().filter(|&n| n > 0).is_none()
        {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: format!("invalid proxy port '{p}'"),
            });
        }
    }

    Ok(format!("{scheme}://{authority}"))
}

fn parse_shard_slice_opt(key: &str, raw: &str) -> Result<Option<ShardSlice>, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("all") || trimmed.eq_ignore_ascii_case("auto") {
        return Ok(Some(ShardSlice::All));
    }
    if trimmed.eq_ignore_ascii_case("none") {
        return Ok(Some(ShardSlice::None));
    }

    let (range_part, total) = match trimmed.split_once('/') {
        Some((r, t_str)) => {
            let t = t_str
                .trim()
                .parse::<u32>()
                .map_err(|e| ConfigError::InvalidValue {
                    key: key.to_owned(),
                    reason: format!("invalid total shard count '{t_str}': {e}"),
                })?;
            if t == 0 {
                return Err(ConfigError::InvalidValue {
                    key: key.to_owned(),
                    reason: "total shard count must be >= 1".to_owned(),
                });
            }
            (r.trim(), Some(t))
        }
        None => (trimmed, None),
    };

    let Some((start_str, end_str)) = range_part.split_once("..") else {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!(
                "invalid shard range '{trimmed}': expected 'start..end', 'start..end/total', 'all', or 'none'"
            ),
        });
    };

    let start = start_str
        .trim()
        .parse::<u32>()
        .map_err(|e| ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!("invalid shard start '{start_str}': {e}"),
        })?;
    let end = end_str
        .trim()
        .parse::<u32>()
        .map_err(|e| ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!("invalid shard end '{end_str}': {e}"),
        })?;

    if start >= end {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!("shard start ({start}) must be strictly less than end ({end})"),
        });
    }

    if let Some(t) = total {
        if end > t {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: format!("shard end ({end}) cannot exceed total shard count ({t})"),
            });
        }
    }

    Ok(Some(ShardSlice::Range { start, end, total }))
}

fn normalize_pool_name(full_key: &str, raw_name: &str) -> Result<String, ConfigError> {
    let norm = raw_name.trim().to_ascii_lowercase();
    if norm.is_empty() || norm == "default" {
        return Err(ConfigError::InvalidValue {
            key: full_key.to_owned(),
            reason: "named pool suffix cannot be empty or 'default'".to_owned(),
        });
    }
    if !norm.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(ConfigError::InvalidValue {
            key: full_key.to_owned(),
            reason: "named pool suffix may only contain ASCII letters, digits, or '_'".to_owned(),
        });
    }
    Ok(norm)
}

fn read_non_empty(key: &str) -> Result<Option<String>, ConfigError> {
    let Some(raw) = std::env::var_os(key) else {
        return Ok(None);
    };
    let s = raw.into_string().map_err(|_| ConfigError::InvalidValue {
        key: key.to_owned(),
        reason: "value must be valid UTF-8".to_owned(),
    })?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_owned()))
    }
}

/// Isolated per-module `.env` key-value store.
/// Never touches global `std::env`, preventing cross-module key collisions.
#[derive(Clone, Default)]
pub struct ModuleEnv {
    module_id: String,
    vars: Arc<HashMap<String, String>>,
}

impl fmt::Debug for ModuleEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModuleEnv")
            .field("module_id", &self.module_id)
            .field("var_count", &self.vars.len())
            .field("values", &"<redacted>")
            .finish()
    }
}

impl ModuleEnv {
    pub fn load_for_module(
        module_id: &str,
        override_dir: Option<&Path>,
    ) -> Result<Self, ConfigError> {
        if module_id.is_empty()
            || !module_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(ConfigError::InvalidValue {
                key: "module_id".into(),
                reason: format!("invalid module_id '{module_id}'"),
            });
        }

        let candidate = resolve_module_env_path(module_id, override_dir);

        let Some(path) = candidate else {
            return Ok(Self {
                module_id: module_id.to_owned(),
                vars: Arc::new(HashMap::new()),
            });
        };

        let mut map = HashMap::new();
        for item in dotenvy::from_path_iter(&path)? {
            let (k, v) = item?;
            map.insert(k, v);
        }

        Ok(Self {
            module_id: module_id.to_owned(),
            vars: Arc::new(map),
        })
    }

    pub fn module_id(&self) -> &str {
        &self.module_id
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars
            .get(key)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn require(&self, key: &str) -> Result<&str, ConfigError> {
        self.get(key)
            .ok_or_else(|| ConfigError::MissingEnv(format!("{}.{}", self.module_id, key)))
    }

    pub fn parse<T>(&self, key: &str) -> Result<T, ConfigError>
    where
        T: FromStr,
        T::Err: fmt::Display,
    {
        let raw = self.require(key)?;
        raw.parse::<T>().map_err(|e| ConfigError::InvalidValue {
            key: format!("{}.{}", self.module_id, key),
            reason: e.to_string(),
        })
    }

    /// Panic-safe Discord snowflake ID parser (rejects 0 or non-numeric strings cleanly).
    pub fn parse_id<M>(&self, key: &str) -> Result<Id<M>, ConfigError> {
        let raw = self.require(key)?;
        let nz = raw
            .parse::<NonZeroU64>()
            .map_err(|e| ConfigError::InvalidValue {
                key: format!("{}.{}", self.module_id, key),
                reason: format!("invalid Discord ID: {e}"),
            })?;
        Ok(Id::from(nz))
    }

    pub fn parse_or<T>(&self, key: &str, default: T) -> T
    where
        T: FromStr,
    {
        self.get(key)
            .and_then(|raw| raw.parse::<T>().ok())
            .unwrap_or(default)
    }
}

fn resolve_module_env_path(module_id: &str, override_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = override_dir {
        let p = dir.join(module_id).join(".env");
        if !p.is_file() {
            tracing::warn!(
                module = module_id,
                path = %p.display(),
                "MODULES_DIR is set but module .env file was not found"
            );
            return None;
        }
        return Some(p);
    }

    let prod_path = Path::new("modules").join(module_id).join(".env");
    if prod_path.is_file() {
        return Some(prod_path);
    }

    let dev_path = Path::new("src")
        .join("modules")
        .join(module_id)
        .join(".env");
    if dev_path.is_file() {
        return Some(dev_path);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_shard_slices() {
        assert_eq!(
            parse_shard_slice_opt("SHARDS", "all").unwrap(),
            Some(ShardSlice::All)
        );
        assert_eq!(
            parse_shard_slice_opt("SHARDS", "AUTO").unwrap(),
            Some(ShardSlice::All)
        );
        assert_eq!(
            parse_shard_slice_opt("SHARDS", "none").unwrap(),
            Some(ShardSlice::None)
        );
        assert_eq!(
            parse_shard_slice_opt("SHARDS", "0..10").unwrap(),
            Some(ShardSlice::Range {
                start: 0,
                end: 10,
                total: None
            })
        );
        assert_eq!(
            parse_shard_slice_opt("SHARDS", "10..20/100").unwrap(),
            Some(ShardSlice::Range {
                start: 10,
                end: 20,
                total: Some(100)
            })
        );
    }

    #[test]
    fn rejects_invalid_shard_slices() {
        assert!(parse_shard_slice_opt("SHARDS", "10..5").is_err());
        assert!(parse_shard_slice_opt("SHARDS", "5..5").is_err());
        assert!(parse_shard_slice_opt("SHARDS", "0..20/10").is_err());
        assert!(parse_shard_slice_opt("SHARDS", "0..10/0").is_err());
        assert!(parse_shard_slice_opt("SHARDS", "garbage").is_err());
    }

    #[test]
    fn validate_proxy_url_checks_host_port_and_ipv6() {
        assert_eq!(
            validate_proxy_url("K", "HTTP://10.0.0.5:3000/".into()).unwrap(),
            "http://10.0.0.5:3000"
        );
        assert_eq!(
            validate_proxy_url("K", "https://[::1]:8443".into()).unwrap(),
            "https://[::1]:8443"
        );
        assert!(validate_proxy_url("K", "http://:3000".into()).is_err());
        assert!(validate_proxy_url("K", "http://host:abc".into()).is_err());
        assert!(validate_proxy_url("K", "http://host:0".into()).is_err());
        assert!(validate_proxy_url("K", "http://host:+3000".into()).is_err());
        assert!(validate_proxy_url("K", "http://host:80:90".into()).is_err());
        assert!(validate_proxy_url("K", "http://[not-ipv6]:3000".into()).is_err());
        assert!(validate_proxy_url("K", "http://host:3000///".into()).is_err());
        assert!(validate_proxy_url("K", "http://host\\evil".into()).is_err());
    }

    #[test]
    fn shell_config_and_module_env_debug_redact_secrets() {
        let mut vars = HashMap::new();
        vars.insert("BOT_TOKEN".to_owned(), "secret_mod_tok".to_owned());
        let env = ModuleEnv {
            module_id: "test_mod".to_owned(),
            vars: Arc::new(vars),
        };
        assert!(!format!("{env:?}").contains("secret_mod_tok"));

        let cfg = ShellConfig {
            guild_name: "Test".into(),
            database_url: Some("postgres://u:secret_pg@localhost/db".into()),
            pg_max_connections: 1,
            extra_pg: BTreeMap::from([("logs".into(), ("postgres://u:secret_logs@h/d".into(), 5))]),
            redis_url: Some("redis://:secret_redis@localhost".into()),
            extra_redis: BTreeMap::new(),
            sqlite_path: PathBuf::from("./data/shell.db"),
            extra_sqlite: BTreeMap::new(),
            shards: None,
            bot_shards: BTreeMap::new(),
            rest_proxy_url: None,
            bot_rest_proxies: BTreeMap::new(),
            api_enabled: true,
            api_bind: "127.0.0.1:5566".parse().unwrap(),
            api_secret: Some("secret_api_key".into()),
            cors_origins: vec![],
            modules_dir: None,
            broadcast_capacity: 64,
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("secret_pg"));
        assert!(!rendered.contains("secret_logs"));
        assert!(!rendered.contains("secret_redis"));
        assert!(!rendered.contains("secret_api_key"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn load_for_module_rejects_path_traversal() {
        assert!(ModuleEnv::load_for_module("../secret", None).is_err());
        assert!(ModuleEnv::load_for_module("a/b", None).is_err());
        assert!(ModuleEnv::load_for_module("", None).is_err());
    }

    #[test]
    fn dotenv_errors_redact_line_contents_in_display_debug_and_source() {
        use std::error::Error as _;

        let raw = dotenvy::Error::LineParse("BOT_TOKEN=super_secret_value bad".to_owned(), 10);
        let err = ConfigError::from(raw);

        let display = format!("{err}");
        let debug = format!("{err:?}");
        assert!(!display.contains("super_secret_value"));
        assert!(!debug.contains("super_secret_value"));
        assert!(display.contains("byte 10"));
        assert!(display.contains("redacted"));
        assert!(debug.contains("redacted"));
        assert!(err.source().is_none());

        let io_err = ConfigError::from(dotenvy::Error::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )));
        assert!(io_err.source().is_some());
    }
}
