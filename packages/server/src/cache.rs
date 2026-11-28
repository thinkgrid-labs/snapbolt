use bytes::Bytes;
use moka::future::Cache;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct CachedImage {
    pub data: Bytes,
    pub mime: &'static str,
    /// Strong validator derived from the encoded bytes.
    pub etag: String,
}

/// SHA-256 of the normalized request (see `handler::compute_cache_key`).
pub type CacheKey = [u8; 32];

pub type ImageCache = Cache<CacheKey, Arc<CachedImage>>;

/// Heap bytes one entry costs beyond its payload: moka's bookkeeping, the
/// `Arc<CachedImage>` and its ETag string. Measured with
/// `examples/cache_overhead.rs` (about 420 B with a 32-byte key); rounded up.
pub const ENTRY_OVERHEAD_BYTES: u32 = 512;

pub fn build_cache(max_bytes: u64, ttl: Duration) -> ImageCache {
    Cache::builder()
        .weigher(|_key: &CacheKey, value: &Arc<CachedImage>| {
            u32::try_from(value.data.len())
                .unwrap_or(u32::MAX)
                .saturating_add(ENTRY_OVERHEAD_BYTES)
        })
        .max_capacity(max_bytes)
        .time_to_live(ttl)
        .build()
}
