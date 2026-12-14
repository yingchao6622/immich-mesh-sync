//! Bounded input for the formal original audit. Only one original per group
//! is inspected at a time, even when an audit is retried.
use sha1::{Digest, Sha1};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::AsyncWriteExt;

const HEAP_LIMIT: usize = 8 * 1024 * 1024;

pub(super) enum Body {
    Small(Vec<u8>),
    Large(std::fs::File),
}
impl Body {
    pub(super) fn inspect<T>(
        self,
        inspect: impl FnOnce(&[u8]) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        match self {
            Self::Small(bytes) => inspect(&bytes),
            Self::Large(file) => {
                // SAFETY: tempfile_in creates a private unnamed file. The only
                // writer has been flushed and consumed. No path or file handle
                // escapes; the read-only mapping is dropped before the file.
                let mapped = unsafe { memmap2::Mmap::map(&file) }.map_err(|_| "temp_error")?;
                inspect(&mapped)
            }
        }
    }
}

pub(super) async fn receive(
    mut response: reqwest::Response,
    limit: usize,
    dir: &Path,
    downloaded: Option<&AtomicUsize>,
) -> Result<(Body, String), &'static str> {
    let declared = response.content_length();
    if declared.is_some_and(|n| n > limit as u64) {
        return Err("over_limit");
    }
    let mut hash = Sha1::new();
    let mut small = Vec::new();
    let mut disk = None;
    let mut total = 0;
    while let Some(chunk) = response.chunk().await.map_err(|_| "read_error")? {
        if let Some(counter) = downloaded {
            counter.fetch_add(chunk.len(), Ordering::Relaxed);
        }
        if chunk.len() > limit - total {
            return Err("over_limit");
        }
        total += chunk.len();
        hash.update(&chunk);
        if total > HEAP_LIMIT && disk.is_none() {
            let dir = dir.to_owned();
            let file = tokio::task::spawn_blocking(move || {
                std::fs::create_dir_all(&dir)?;
                tempfile::tempfile_in(dir)
            })
            .await
            .map_err(|_| "temp_error")?
            .map_err(|_| "temp_error")?;
            let mut file = tokio::fs::File::from_std(file);
            file.write_all(&small).await.map_err(|_| "temp_error")?;
            small = Vec::new();
            disk = Some(file);
        }
        if let Some(file) = &mut disk {
            file.write_all(&chunk).await.map_err(|_| "temp_error")?;
        } else {
            small.extend_from_slice(&chunk);
        }
    }
    if total == 0 || declared.is_some_and(|n| n != total as u64) {
        return Err("read_error");
    }
    let body = if let Some(mut file) = disk {
        file.flush().await.map_err(|_| "temp_error")?;
        Body::Large(file.into_std().await)
    } else {
        Body::Small(small)
    };
    Ok((body, hex::encode(hash.finalize())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body as HttpBody, routing::get};
    use bytes::Bytes;

    #[tokio::test]
    async fn streamed_original_enforces_limit_without_content_length_and_removes_spool() {
        const MIB: usize = 1024 * 1024;
        let mock = Router::new().route(
            "/",
            get(|| async {
                let chunk = Bytes::from(vec![17; MIB]);
                HttpBody::from_stream(futures_util::stream::iter(
                    (0..33).map(move |_| Ok::<_, std::io::Error>(chunk.clone())),
                ))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let get = || reqwest::get(&url);
        let received = AtomicUsize::default();
        let response = get().await.unwrap();
        assert!(response.content_length().is_none());
        let (file, hash) = receive(response, 33 * MIB, dir.path(), Some(&received))
            .await
            .unwrap();
        assert!(matches!(file, Body::Large(_)));
        assert_eq!(received.load(Ordering::Relaxed), 33 * MIB);
        file.inspect(|bytes| {
            assert_eq!(bytes.len(), 33 * MIB);
            assert_eq!(bytes[32 * MIB], 17);
            assert_eq!(hash, hex::encode(Sha1::digest(bytes)));
            Ok(())
        })
        .unwrap();
        assert!(matches!(
            receive(get().await.unwrap(), 9 * MIB, dir.path(), None).await,
            Err("over_limit")
        ));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let not_dir = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        assert!(matches!(
            receive(get().await.unwrap(), 33 * MIB, not_dir.path(), None).await,
            Err("temp_error")
        ));
    }
}
