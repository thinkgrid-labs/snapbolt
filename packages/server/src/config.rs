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
    /// In-memory cache size. Default: 500 MiB, or a quarter of the container's
    /// memory limit if that is smaller.
    pub cache_max_bytes: u64,
    pub cache_ttl: Duration,
    pub default_quality: u8,
    /// Largest upstream response body accepted, in bytes.
    pub max_source_bytes: u64,
    pub max_redirects: usize,
    pub fetch_timeout: Duration,
    pub connect_timeout: Duration,
    /// Maximum non-AVIF images fetched/processed at the same time.
    pub max_concurrent_jobs: usize,
    /// Maximum AVIF images fetched/processed at the same time, in a lane of their
    /// own (they never take `max_concurrent_jobs` slots). Default: half the CPUs,
    /// at least 1.
    pub max_concurrent_avif_jobs: usize,
    /// AVIF requests that may wait for an AVIF slot; more get 503 at once.
    /// Default: twice `max_concurrent_avif_jobs`.
    pub max_queued_avif_jobs: usize,
    /// Total estimated memory (see `snapbolt_core::estimate_memory`) that concurrent
    /// jobs may use. A job waits for room (up to `queue_timeout`), and a job that
    /// needs more than the whole budget is rejected with 422. `None` = no budget
    /// (only `max_concurrent_jobs` applies). Default: derived from the container's
    /// memory limit; none outside a memory-limited container.
    pub memory_budget_bytes: Option<u64>,
    /// Memory limit of this process's cgroup (container), detected at startup.
    pub memory_limit_bytes: Option<u64>,
    /// How long a request may wait for a job slot before getting 503.
    pub queue_timeout: Duration,
    /// `max-age` for successful responses, in seconds.
    pub cache_control_max_age: u64,
    /// Add `immutable` to `Cache-Control` (only safe if source URLs never change content).
    pub cache_control_immutable: bool,
    /// Allowed CORS origins. Empty = `*`.
    pub cors_allowed_origins: Vec<String>,
    /// Base URL that relative `url` paths resolve against (S3-compatible bucket,
    /// CDN or site origin). Always ends with `/`.
    pub origin: Option<url::Url>,
    pub limits: Limits,
}

/// Cache size outside a memory-limited container.
pub const DEFAULT_CACHE_MAX_BYTES: u64 = 500 * 1024 * 1024;
/// Default `MAX_AVIF_OUTPUT_PIXELS` for the server: 2560 x 1920 (4.9 MP; a 2560 px
/// wide 4:3 or 3:2 image). About 200 MiB and several CPU-seconds per job at the limit.
pub const DEFAULT_MAX_AVIF_OUTPUT_PIXELS: u64 = 2560 * 1920;
/// Smallest accepted memory budget.
pub const MIN_MEMORY_BUDGET_BYTES: u64 = 16 * 1024 * 1024;

/// Parses a cgroup memory limit file (`memory.max` or `memory.limit_in_bytes`).
/// `max`, and the near-`i64::MAX` value cgroup v1 uses for "no limit", are `None`.
pub fn parse_cgroup_memory_limit(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if raw == "max" {
        return None;
    }
    raw.parse::<u64>().ok().filter(|&v| v > 0 && v < (1 << 60))
}

/// Memory limit of the cgroup this process runs in (v2, then v1), if any.
pub fn container_memory_limit() -> Option<u64> {
    [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ]
    .iter()
    .find_map(|p| std::fs::read_to_string(p).ok())
    .and_then(|s| parse_cgroup_memory_limit(&s))
}

/// Default cache size: 500 MiB, capped at a quarter of the memory limit.
pub fn default_cache_max_bytes(memory_limit: Option<u64>) -> u64 {
    memory_limit.map_or(DEFAULT_CACHE_MAX_BYTES, |l| {
        DEFAULT_CACHE_MAX_BYTES.min(l / 4)
    })
}

/// Default job memory budget: three quarters of what the cache leaves of the
/// memory limit (the rest covers the runtime, allocator retention and estimate
/// error), at least [`MIN_MEMORY_BUDGET_BYTES`]. `None` without a limit.
pub fn default_memory_budget(memory_limit: Option<u64>, cache_max_bytes: u64) -> Option<u64> {
    memory_limit.map(|l| (l.saturating_sub(cache_max_bytes) / 4 * 3).max(MIN_MEMORY_BUDGET_BYTES))
}

impl Default for Config {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        let memory_limit = container_memory_limit();
        let cache_max_bytes = default_cache_max_bytes(memory_limit);
        Self {
            port: 3000,
            allowed_domains: Vec::new(),
            allow_private_networks: false,
            cache_max_bytes,
            cache_ttl: Duration::from_secs(3600),
            default_quality: 80,
            max_source_bytes: 25 * 1024 * 1024,
            max_redirects: 3,
            fetch_timeout: Duration::from_secs(20),
            connect_timeout: Duration::from_secs(5),
            max_concurrent_jobs: cpus,
            max_concurrent_avif_jobs: (cpus / 2).max(1),
            max_queued_avif_jobs: (cpus / 2).max(1) * 2,
            memory_budget_bytes: default_memory_budget(memory_limit, cache_max_bytes),
            memory_limit_bytes: memory_limit,
            queue_timeout: Duration::from_secs(10),
            cache_control_max_age: 86_400,
            cache_control_immutable: false,
            cors_allowed_origins: Vec::new(),
            origin: None,
            limits: Limits {
                max_avif_output_pixels: DEFAULT_MAX_AVIF_OUTPUT_PIXELS,
                ..Limits::default()
            },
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

/// Parses an origin base URL (http/https, no credentials/query) and ensures a trailing `/`.
pub fn parse_origin(raw: &str) -> anyhow::Result<url::Url> {
    let mut u = url::Url::parse(raw).with_context(|| format!("invalid ORIGIN_BASE_URL {raw:?}"))?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        bail!("ORIGIN_BASE_URL must be an absolute http(s) URL");
    }
    if !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        bail!("ORIGIN_BASE_URL must not contain credentials, a query or a fragment");
    }
    if !u.path().ends_with('/') {
        let path = format!("{}/", u.path());
        u.set_path(&path);
    }
    Ok(u)
}

impl Config {
    /// Resolves a relative `/path` against the configured origin, refusing paths
    /// that would escape the origin's base path.
    pub fn resolve_relative(&self, path: &str) -> Result<url::Url, &'static str> {
        let origin = self
            .origin
            .as_ref()
            .ok_or("relative urls require ORIGIN_BASE_URL")?;
        if path.contains('\\') || path.starts_with("//") {
            return Err("invalid path");
        }
        let joined = origin
            .join(path.trim_start_matches('/'))
            .map_err(|_| "invalid path")?;
        if joined.origin() != origin.origin() || !joined.path().starts_with(origin.path()) {
            return Err("path escapes ORIGIN_BASE_URL");
        }
        Ok(joined)
    }

    /// True if `url` lies inside the configured origin: same scheme, host and port,
    /// and a path under the origin's base path (dot segments are already resolved
    /// by URL parsing).
    pub fn within_origin(&self, url: &url::Url) -> bool {
        self.origin
            .as_ref()
            .is_some_and(|o| url.origin() == o.origin() && url.path().starts_with(o.path()))
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let d = Config::default();
        let mut limits = d.limits;
        if let Some(v) = parse("MAX_INPUT_PIXELS")? {
            limits.max_input_pixels = v;
        }
        if let Some(v) = parse("MAX_OUTPUT_DIMENSION")? {
            limits.max_output_dimension = v;
        }
        if let Some(v) = parse("MAX_AVIF_OUTPUT_PIXELS")? {
            limits.max_avif_output_pixels = v;
        }
        let max_concurrent_avif_jobs =
            parse("MAX_CONCURRENT_AVIF_JOBS")?.unwrap_or(d.max_concurrent_avif_jobs);

        let origin = match var("ORIGIN_BASE_URL") {
            None => None,
            Some(raw) => Some(parse_origin(&raw)?),
        };
        let mut allowed_domains = list("ALLOWED_DOMAINS");
        if let Some(host) = origin.as_ref().and_then(|o| o.host_str()) {
            // The origin is always allowed; add it so an allowlist cannot lock it out.
            if !allowed_domains.is_empty() && !allowed_domains.iter().any(|d| d == host) {
                allowed_domains.push(host.to_ascii_lowercase());
            }
        }

        let cache_max_bytes = parse("CACHE_MAX_BYTES")?.unwrap_or(d.cache_max_bytes);
        let memory_budget_bytes = match parse::<u64>("MEMORY_BUDGET_BYTES")? {
            Some(0) => None,
            Some(v) => Some(v),
            None => default_memory_budget(d.memory_limit_bytes, cache_max_bytes),
        };
        let cfg = Config {
            port: parse("PORT")?.unwrap_or(d.port),
            allowed_domains,
            allow_private_networks: parse_bool("ALLOW_PRIVATE_NETWORKS")?
                .unwrap_or(d.allow_private_networks),
            cache_max_bytes,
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
            max_concurrent_avif_jobs,
            max_queued_avif_jobs: parse("MAX_QUEUED_AVIF_JOBS")?
                .unwrap_or(max_concurrent_avif_jobs.saturating_mul(2)),
            memory_budget_bytes,
            memory_limit_bytes: d.memory_limit_bytes,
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
            origin,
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
        if self.max_concurrent_avif_jobs == 0 {
            bail!("MAX_CONCURRENT_AVIF_JOBS must be at least 1 (set MAX_AVIF_OUTPUT_PIXELS=0 to turn AVIF off)");
        }
        if self.max_source_bytes == 0 {
            bail!("MAX_SOURCE_BYTES must be at least 1");
        }
        if self
            .memory_budget_bytes
            .is_some_and(|b| b < MIN_MEMORY_BUDGET_BYTES)
        {
            bail!("MEMORY_BUDGET_BYTES must be at least 16 MiB (16777216), or 0 to disable");
        }
        if !(1..=16_384).contains(&self.limits.max_output_dimension) {
            bail!("MAX_OUTPUT_DIMENSION must be from 1 to 16384");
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

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn cgroup_limit_parsing() {
        assert_eq!(parse_cgroup_memory_limit("536870912\n"), Some(512 * MIB));
        assert_eq!(parse_cgroup_memory_limit("max\n"), None);
        // cgroup v1 "unlimited"
        assert_eq!(parse_cgroup_memory_limit("9223372036854771712"), None);
        assert_eq!(parse_cgroup_memory_limit("0"), None);
        assert_eq!(parse_cgroup_memory_limit("garbage"), None);
    }

    #[test]
    fn memory_defaults_follow_the_container_limit() {
        assert_eq!(default_cache_max_bytes(None), DEFAULT_CACHE_MAX_BYTES);
        assert_eq!(default_memory_budget(None, DEFAULT_CACHE_MAX_BYTES), None);
        // 1 vCPU / 512 MiB: cache 128 MiB, budget 288 MiB.
        assert_eq!(default_cache_max_bytes(Some(512 * MIB)), 128 * MIB);
        assert_eq!(
            default_memory_budget(Some(512 * MIB), 128 * MIB),
            Some(288 * MIB)
        );
        // 2 GiB: the cache stays at 500 MiB.
        assert_eq!(
            default_cache_max_bytes(Some(2048 * MIB)),
            DEFAULT_CACHE_MAX_BYTES
        );
        // A cache configured larger than the limit leaves the minimum budget.
        assert_eq!(
            default_memory_budget(Some(256 * MIB), 1024 * MIB),
            Some(MIN_MEMORY_BUDGET_BYTES)
        );
    }

    #[test]
    fn tiny_memory_budget_is_rejected() {
        let c = Config {
            memory_budget_bytes: Some(MIB),
            ..Config::default()
        };
        assert!(c.validate().is_err());
    }

    fn with_origin(o: &str) -> Config {
        Config {
            origin: Some(parse_origin(o).unwrap()),
            ..Config::default()
        }
    }

    #[test]
    fn parse_origin_normalises_and_validates() {
        assert_eq!(
            parse_origin("https://b.s3.amazonaws.com/img")
                .unwrap()
                .as_str(),
            "https://b.s3.amazonaws.com/img/"
        );
        assert!(parse_origin("ftp://x/").is_err());
        assert!(parse_origin("https://u:p@x/").is_err());
        assert!(parse_origin("https://x/?a=1").is_err());
        assert!(parse_origin("/relative").is_err());
    }

    #[test]
    fn resolve_relative_stays_inside_the_origin() {
        let c = with_origin("https://cdn.example.com/media/");
        assert_eq!(
            c.resolve_relative("/a/b.jpg").unwrap().as_str(),
            "https://cdn.example.com/media/a/b.jpg"
        );
        assert_eq!(
            c.resolve_relative("/a b.jpg").unwrap().as_str(),
            "https://cdn.example.com/media/a%20b.jpg"
        );
        for bad in [
            "/../x.jpg",
            "/a/../../x.jpg",
            "/%2e%2e/x.jpg",
            "//evil.com/x.jpg",
            "/\\evil.com",
        ] {
            assert!(c.resolve_relative(bad).is_err(), "{bad}");
        }
        assert!(Config::default().resolve_relative("/a.jpg").is_err());
    }

    #[test]
    fn within_origin_needs_scheme_host_port_and_base_path() {
        let c = with_origin("http://localhost:3000/assets/");
        let inside = |u: &str| c.within_origin(&url::Url::parse(u).unwrap());
        assert!(inside("http://localhost:3000/assets/a.png"));
        assert!(inside("http://LOCALHOST:3000/assets/x/y.png"));
        for outside in [
            "http://localhost:3001/assets/a.png",
            "https://localhost:3000/assets/a.png",
            "http://localhost/assets/a.png",
            "http://localhost:3000/admin/delete",
            "http://localhost:3000/assets/../admin",
            "http://localhost:3000/assets/%2e%2e/admin",
            "http://localhost:3000/assetsX/a.png",
            "http://127.0.0.1:3000/assets/a.png",
        ] {
            assert!(!inside(outside), "{outside}");
        }
        assert!(
            !Config::default().within_origin(&url::Url::parse("http://localhost:3000/").unwrap())
        );
    }
}
