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

pub type ImageCache = Cache<String, Arc<CachedImage>>;

pub fn build_cache(max_bytes: u64, ttl: Duration) -> ImageCache {
    Cache::builder()
        .weigher(|_key: &String, value: &Arc<CachedImage>| {
            // Approximate byte size: payload plus a small per-entry overhead.
            u32::try_from(value.data.len())
                .unwrap_or(u32::MAX)
                .saturating_add(128)
        })
        .max_capacity(max_bytes)
        .time_to_live(ttl)
        .build()
}
