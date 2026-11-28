use anyhow::{bail, Context};
use snapbolt_core::Limits;
use std::env;
use std::str::FromStr;
use std::time::Duration;

/// Runtime configuration, read from environment variables at startup.
///
/// Invalid values are a startup error rather than a silent fallback, so a typo in
/// a security-relevant setting can never quietly disable it.
#[derive(Debug, Clone)]
pub struct Config {
    pub port: u16,
    /// Hostname allowlist (exact or subdomain match). Empty = any public host.
    pub allowed_domains: Vec<String>,
    /// Allow fetching from loopback/private/link-local/reserved addresses.
    /// Off by default; only for local development and tests.
    pub allow_private_networks: bool,
    pub cache_max_bytes: u64,
    pub cache_ttl: Duration,
    pub default_quality: u8,
    /// Largest upstream response body accepted, in bytes.
    pub max_source_bytes: u64,
    pub max_redirects: usize,
    pub fetch_timeout: Duration,
    pub connect_timeout: Duration,
    /// Maximum images fetched/processed at the same time.
    pub max_concurrent_jobs: usize,
    /// How long a request may wait for a job slot before getting 503.
    pub queue_timeout: Duration,
    /// `max-age` for successful responses, in seconds.
    pub cache_control_max_age: u64,
    /// Add `immutable` to `Cache-Control` (only safe if source URLs never change content).
    pub cache_control_immutable: bool,
    /// Allowed CORS origins. Empty = `*`.
    pub cors_allowed_origins: Vec<String>,
    pub limits: Limits,
}

impl Default for Config {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        Self {
            port: 3000,
            allowed_domains: Vec::new(),
            allow_private_networks: false,
            cache_max_bytes: 500 * 1024 * 1024,
            cache_ttl: Duration::from_secs(3600),
            default_quality: 80,
            max_source_bytes: 25 * 1024 * 1024,
            max_redirects: 3,
            fetch_timeout: Duration::from_secs(20),
            connect_timeout: Duration::from_secs(5),
            max_concurrent_jobs: cpus,
            queue_timeout: Duration::from_secs(10),
            cache_control_max_age: 86_400,
            cache_control_immutable: false,
            cors_allowed_origins: Vec::new(),
            limits: Limits::default(),
        }
    }
}

fn var(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse<T: FromStr>(name: &str) -> anyhow::Result<Option<T>>
where
    T::Err: std::fmt::Display,
{
    match var(name) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<T>()
            .map(Some)
            .map_err(|e| anyhow::anyhow!("invalid {name}={raw:?}: {e}")),
    }
}

fn parse_bool(name: &str) -> anyhow::Result<Option<bool>> {
    match var(name).as_deref().map(str::to_ascii_lowercase).as_deref() {
        None => Ok(None),
        Some("1" | "true" | "yes" | "on") => Ok(Some(true)),
        Some("0" | "false" | "no" | "off") => Ok(Some(false)),
        Some(other) => bail!("invalid {name}={other:?}: expected true or false"),
    }
}

fn list(name: &str) -> Vec<String> {
    var(name)
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let d = Config::default();
        let mut limits = d.limits;
        if let Some(v) = parse("MAX_INPUT_PIXELS")? {
            limits.max_input_pixels = v;
        }
        if let Some(v) = parse("MAX_OUTPUT_DIMENSION")? {
            limits.max_output_dimension = v;
        }

        let cfg = Config {
            port: parse("PORT")?.unwrap_or(d.port),
            allowed_domains: list("ALLOWED_DOMAINS"),
            allow_private_networks: parse_bool("ALLOW_PRIVATE_NETWORKS")?
                .unwrap_or(d.allow_private_networks),
            cache_max_bytes: parse("CACHE_MAX_BYTES")?.unwrap_or(d.cache_max_bytes),
            cache_ttl: parse("CACHE_TTL_SECS")?
                .map(Duration::from_secs)
                .unwrap_or(d.cache_ttl),
            default_quality: parse("DEFAULT_QUALITY")?.unwrap_or(d.default_quality),
            max_source_bytes: parse("MAX_SOURCE_BYTES")?.unwrap_or(d.max_source_bytes),
            max_redirects: parse("MAX_REDIRECTS")?.unwrap_or(d.max_redirects),
            fetch_timeout: parse("FETCH_TIMEOUT_SECS")?
                .map(Duration::from_secs)
                .unwrap_or(d.fetch_timeout),
            connect_timeout: d.connect_timeout,
            max_concurrent_jobs: parse("MAX_CONCURRENT_JOBS")?.unwrap_or(d.max_concurrent_jobs),
            queue_timeout: parse("QUEUE_TIMEOUT_MS")?
                .map(Duration::from_millis)
                .unwrap_or(d.queue_timeout),
            cache_control_max_age: parse("CACHE_CONTROL_MAX_AGE")?
                .unwrap_or(d.cache_control_max_age),
            cache_control_immutable: parse_bool("CACHE_CONTROL_IMMUTABLE")?
                .unwrap_or(d.cache_control_immutable),
            cors_allowed_origins: var("CORS_ALLOWED_ORIGINS")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && s != "*")
                .collect(),
            limits,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if !(1..=100).contains(&self.default_quality) {
            bail!("DEFAULT_QUALITY must be 1-100");
        }
        if self.max_concurrent_jobs == 0 {
            bail!("MAX_CONCURRENT_JOBS must be at least 1");
        }
        if self.max_source_bytes == 0 {
            bail!("MAX_SOURCE_BYTES must be at least 1");
        }
        if self.limits.max_output_dimension == 0 {
            bail!("MAX_OUTPUT_DIMENSION must be at least 1");
        }
        for d in &self.allowed_domains {
            url::Host::parse(d).with_context(|| format!("invalid ALLOWED_DOMAINS entry {d:?}"))?;
        }
        Ok(())
    }

    /// Returns true if the given hostname is permitted.
    /// If the allowlist is empty, all hosts are allowed (network policy still applies).
    pub fn is_domain_allowed(&self, host: &str) -> bool {
        if self.allowed_domains.is_empty() {
            return true;
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.allowed_domains.iter().any(|d| {
            host == *d
                || host
                    .strip_suffix(d.as_str())
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
    }

    pub fn cache_control(&self) -> String {
        if self.cache_control_immutable {
            format!("public, max-age={}, immutable", self.cache_control_max_age)
        } else {
            format!("public, max-age={}", self.cache_control_max_age)
        }
    }
}
