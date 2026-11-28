//! Heap cost of one image-cache entry beyond its payload.
//!
//! Inserts N entries shaped like the server's (key, `Arc<CachedImage>`) into a
//! moka future cache and reports live heap bytes per entry, minus the payload.
//! Used to set the cache weigher's per-entry overhead.
//!
//! ```bash
//! cargo run --release -p snapbolt-server --example cache_overhead
//! ```

use bytes::Bytes;
use snapbolt_server::cache::{build_cache, CachedImage};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

struct Counting;
static LIVE: AtomicI64 = AtomicI64::new(0);

// SAFETY: forwards every call to `System` unchanged; the counter is statistics only.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as i64, Ordering::Relaxed);
        // SAFETY: caller upholds `alloc`'s contract.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as i64, Ordering::Relaxed);
        // SAFETY: `p` came from `System.alloc` with layout `l`.
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_add(n as i64 - l.size() as i64, Ordering::Relaxed);
        // SAFETY: `p` came from `System` with layout `l`.
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

const N: usize = 20_000;
const PAYLOAD: usize = 1_000;

fn entry(i: usize) -> Arc<CachedImage> {
    Arc::new(CachedImage {
        data: Bytes::from(vec![0u8; PAYLOAD]),
        mime: "image/webp",
        etag: format!("\"{i:032x}\""),
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cache = build_cache(u64::MAX, Duration::from_secs(3600));
    let before = LIVE.load(Ordering::Relaxed);
    for i in 0..N {
        let mut key = [0u8; 32];
        key[..8].copy_from_slice(&(i as u64).to_le_bytes());
        cache.insert(key, entry(i)).await;
    }
    cache.run_pending_tasks().await;
    let after = LIVE.load(Ordering::Relaxed);
    let per_entry = (after - before) as f64 / N as f64;
    println!(
        "entries: {}  heap per entry: {per_entry:.0} B  payload: {PAYLOAD} B  overhead: {:.0} B",
        cache.entry_count(),
        per_entry - PAYLOAD as f64
    );
    println!("weighted size: {} B", cache.weighted_size());
}
