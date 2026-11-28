//! Size-capped upstream download.

use crate::error::AppError;
use crate::net::PolicyError;
use bytes::{Bytes, BytesMut};

fn classify(e: &reqwest::Error) -> AppError {
    // Policy violations surface as errors inside the reqwest error chain
    // (from the redirect policy or the resolver).
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = source {
        if let Some(p) = err.downcast_ref::<PolicyError>() {
            return AppError::Policy(p.clone());
        }
        source = err.source();
    }
    if e.is_timeout() {
        AppError::UpstreamTimeout
    } else if e.is_redirect() {
        AppError::UpstreamRedirect
    } else {
        AppError::UpstreamUnreachable
    }
}

/// Downloads `url`, refusing bodies larger than `max_bytes` (checked against
/// `Content-Length` up front and enforced while streaming).
pub async fn fetch_source(
    client: &reqwest::Client,
    url: &url::Url,
    max_bytes: u64,
) -> Result<Bytes, AppError> {
    let mut resp = client
        .get(url.clone())
        .header(
            reqwest::header::ACCEPT,
            "image/jpeg,image/png,image/webp,*/*;q=0.5",
        )
        .send()
        .await
        .map_err(|e| classify(&e))?;

    let status = resp.status();
    if !status.is_success() {
        return Err(AppError::UpstreamStatus(status.as_u16()));
    }
    if resp.content_length().is_some_and(|len| len > max_bytes) {
        return Err(AppError::SourceTooLarge);
    }

    let capacity = resp
        .content_length()
        .and_then(|l| usize::try_from(l).ok())
        .unwrap_or(0)
        .min(usize::try_from(max_bytes).unwrap_or(usize::MAX));
    let mut buf = BytesMut::with_capacity(capacity);
    while let Some(chunk) = resp.chunk().await.map_err(|e| classify(&e))? {
        let new_len = u64::try_from(buf.len())
            .unwrap_or(u64::MAX)
            .saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if new_len > max_bytes {
            return Err(AppError::SourceTooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf.freeze())
}
