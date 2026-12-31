use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use tokio::sync::{watch, Mutex};
use tokio::time::sleep;
use vela_core::manifest::{ByteRange, SegmentKey};
use vela_core::segment_probe::{
    is_unexpected_error_content_type, validated_segment, SegmentIssue, SegmentRole,
};
use vela_core::url::{SafeHttpUrl, ScopedHeaders};

use crate::crypto::decrypt_aes128_cbc;
use crate::error::EngineError;
use crate::http_client::{get_with_scoped_redirects_with_policy, parse_retry_after};
use crate::rate_control::{check_stop, BandwidthLimiter, StopSignal};

type KeySlot = Arc<Mutex<Option<[u8; 16]>>>;

#[derive(Debug, Clone, Default)]
pub struct KeyCache {
    slots: Arc<Mutex<HashMap<String, KeySlot>>>,
}

pub(crate) enum KeyFetchFailure {
    RateLimited {
        status: u16,
        retry_after: Option<Duration>,
    },
    Expired(EngineError),
    Transient(EngineError),
    Fatal(EngineError),
}

impl KeyCache {
    pub async fn get_or_fetch(
        &self,
        client: &Client,
        key_url: &SafeHttpUrl,
        scoped_headers: Option<&ScopedHeaders>,
    ) -> Result<[u8; 16], EngineError> {
        self.get_or_fetch_cancellable(client, key_url, scoped_headers, 30, None, true)
            .await
            .map_err(|failure| match failure {
                KeyFetchFailure::RateLimited { .. } => EngineError::RateLimitExhausted {
                    url: key_url.to_string(),
                },
                KeyFetchFailure::Expired(e)
                | KeyFetchFailure::Transient(e)
                | KeyFetchFailure::Fatal(e) => e,
            })
    }

    pub(crate) async fn get_or_fetch_cancellable(
        &self,
        client: &Client,
        key_url: &SafeHttpUrl,
        scoped_headers: Option<&ScopedHeaders>,
        max_retry_after_secs: u64,
        stop_rx: Option<&watch::Receiver<StopSignal>>,
        allow_private_network: bool,
    ) -> Result<[u8; 16], KeyFetchFailure> {
        let cache_key = key_url.as_str().to_string();
        let slot = {
            let mut map = self.slots.lock().await;
            Arc::clone(
                map.entry(cache_key.clone())
                    .or_insert_with(|| Arc::new(Mutex::new(None))),
            )
        };

        let mut cached = slot.lock().await;
        if let Some(existing) = *cached {
            return Ok(existing);
        }
        if let Some(rx) = stop_rx {
            check_stop(rx).map_err(KeyFetchFailure::Fatal)?;
        }

        let (resp, _) = get_with_scoped_redirects_with_policy(
            client,
            key_url,
            scoped_headers,
            None,
            allow_private_network,
        )
        .await
        .map_err(|err| match err {
            EngineError::Http(e) => KeyFetchFailure::Transient(EngineError::Http(e)),
            other => KeyFetchFailure::Fatal(other),
        })?;
        let status = resp.status();
        let code = status.as_u16();
        if code == 429 || code == 503 {
            let retry_after = parse_retry_after(resp.headers(), max_retry_after_secs);
            return Err(KeyFetchFailure::RateLimited {
                status: code,
                retry_after,
            });
        }
        if matches!(code, 401 | 403 | 410) {
            return Err(KeyFetchFailure::Expired(EngineError::HttpStatus {
                status: code,
                url: cache_key,
            }));
        }
        if status.is_server_error() {
            return Err(KeyFetchFailure::Transient(EngineError::HttpStatus {
                status: code,
                url: cache_key,
            }));
        }
        if !status.is_success() {
            return Err(KeyFetchFailure::Fatal(EngineError::HttpStatus {
                status: code,
                url: cache_key,
            }));
        }
        let body = resp
            .bytes()
            .await
            .map_err(|e| KeyFetchFailure::Transient(EngineError::Http(e)))?;
        let key_bytes: [u8; 16] = body.as_ref().try_into().map_err(|_| {
            KeyFetchFailure::Fatal(EngineError::Decryption(format!(
                "expected 16-byte AES-128 key, got {} bytes",
                body.len()
            )))
        })?;

        *cached = Some(key_bytes);
        Ok(key_bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryCause {
    Transport,
    Server,
    Integrity,
}

impl RetryCause {
    // Invalid payloads get at most one retry within the existing per-segment budget.
    pub(crate) fn integrity_exhausted(self, previous_attempts: u32) -> bool {
        self == Self::Integrity && previous_attempts > 0
    }
}

#[derive(Debug)]
pub enum SegmentOutcome {
    Completed {
        bytes: u64,
        sha256_hex: String,
        http2: bool,
    },
    RateLimited {
        status: u16,
        retry_after: Option<Duration>,
    },
    TransientError {
        message: String,
        cause: RetryCause,
    },
    FatalError(EngineError),
}

pub struct SegmentRequest<'a> {
    pub client: &'a Client,
    pub url: &'a SafeHttpUrl,
    pub byte_range: Option<ByteRange>,
    pub key: Option<&'a SegmentKey>,
    pub key_cache: &'a KeyCache,
    pub scoped_headers: Option<&'a ScopedHeaders>,
    pub bandwidth_limiter: Option<&'a BandwidthLimiter>,
    pub stop_rx: &'a watch::Receiver<StopSignal>,
    pub output_path: &'a Path,
    pub max_retry_after_secs: u64,
    pub allow_private_network: bool,
}

pub async fn fetch_single_segment(req: SegmentRequest<'_>) -> SegmentOutcome {
    fetch_for_role(req, SegmentRole::Standalone).await
}

fn invalid_response() -> SegmentOutcome {
    SegmentOutcome::TransientError {
        message: EngineError::IncompleteMedia.to_string(),
        cause: RetryCause::Integrity,
    }
}

pub(crate) async fn fetch_for_role(req: SegmentRequest<'_>, role: SegmentRole) -> SegmentOutcome {
    if let Err(err) = check_stop(req.stop_rx) {
        return SegmentOutcome::FatalError(err);
    }

    let range = req.byte_range.map(|br| (br.offset, br.length));
    let mut resp = match get_with_scoped_redirects_with_policy(
        req.client,
        req.url,
        req.scoped_headers,
        range,
        req.allow_private_network,
    )
    .await
    {
        Ok((r, _)) => r,
        Err(EngineError::Http(e)) => {
            return SegmentOutcome::TransientError {
                message: e.to_string(),
                cause: RetryCause::Transport,
            };
        }
        Err(other) => return SegmentOutcome::FatalError(other),
    };

    let status = resp.status();
    let code = status.as_u16();
    if code == 429 || code == 503 {
        let retry_after = parse_retry_after(resp.headers(), req.max_retry_after_secs);
        return SegmentOutcome::RateLimited {
            status: code,
            retry_after,
        };
    }
    if status.is_server_error() {
        return SegmentOutcome::TransientError {
            message: format!("HTTP {}", status.as_u16()),
            cause: RetryCause::Server,
        };
    }
    if !status.is_success() {
        return SegmentOutcome::FatalError(EngineError::HttpStatus {
            status: status.as_u16(),
            url: req.url.to_string(),
        });
    }
    if req.byte_range.is_some() && status != reqwest::StatusCode::PARTIAL_CONTENT {
        return SegmentOutcome::FatalError(EngineError::StreamAborted(format!(
            "expected HTTP 206 Partial Content for byte-range segment, got {} ({})",
            status.as_u16(),
            req.url
        )));
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    if is_unexpected_error_content_type(content_type) {
        return invalid_response();
    }
    let expects_ts = content_type
        .and_then(|mime| mime.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("video/mp2t"));
    if let Some(br) = req.byte_range {
        if !crate::direct_range::matches_requested_range(&resp, br.offset, br.length, None) {
            return invalid_response();
        }
    }

    let http2 = resp.version() == reqwest::Version::HTTP_2;
    let expected_len = req.byte_range.map(|br| br.length).or(resp.content_length());
    let mut body = Vec::with_capacity(expected_len.map_or(0, |n| n.min(4 * 1024 * 1024) as usize));

    loop {
        if let Err(err) = check_stop(req.stop_rx) {
            return SegmentOutcome::FatalError(err);
        }
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                if let Some(br) = req.byte_range {
                    if (body.len() as u64).saturating_add(chunk.len() as u64) > br.length {
                        return SegmentOutcome::FatalError(EngineError::ContentLengthMismatch {
                            url: req.url.to_string(),
                            expected: br.length,
                            actual: (body.len() as u64).saturating_add(chunk.len() as u64),
                        });
                    }
                }
                if let Some(limiter) = req.bandwidth_limiter {
                    if let Err(err) = limiter.consume(chunk.len() as u64, req.stop_rx).await {
                        return SegmentOutcome::FatalError(err);
                    }
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) => {
                return SegmentOutcome::TransientError {
                    message: format!("stream read interrupted: {e}"),
                    cause: RetryCause::Transport,
                };
            }
        }
    }

    if body.is_empty() || expected_len.is_some_and(|n| n != body.len() as u64) {
        return invalid_response();
    }

    let payload = if let Some(seg_key) = req.key {
        let raw_key = match req
            .key_cache
            .get_or_fetch_cancellable(
                req.client,
                &seg_key.uri,
                req.scoped_headers,
                req.max_retry_after_secs,
                Some(req.stop_rx),
                req.allow_private_network,
            )
            .await
        {
            Ok(k) => k,
            Err(KeyFetchFailure::RateLimited {
                status,
                retry_after,
            }) => {
                return SegmentOutcome::RateLimited {
                    status,
                    retry_after,
                };
            }
            Err(KeyFetchFailure::Expired(e) | KeyFetchFailure::Fatal(e)) => {
                return SegmentOutcome::FatalError(e);
            }
            Err(KeyFetchFailure::Transient(e)) => {
                return SegmentOutcome::TransientError {
                    message: format!("AES key fetch failed: {e}"),
                    cause: RetryCause::Transport,
                };
            }
        };
        match decrypt_aes128_cbc(&raw_key, &seg_key.iv, &body) {
            Ok(plain) => plain,
            Err(e) => return SegmentOutcome::FatalError(e),
        }
    } else {
        body
    };

    let clean_payload = match validated_segment(&payload, role, expects_ts) {
        Ok(data) => data,
        Err(SegmentIssue::Invalid) => return invalid_response(),
        Err(SegmentIssue::MissingInitialization) => {
            return SegmentOutcome::FatalError(EngineError::IncompleteMedia)
        }
    };
    let bytes_written = clean_payload.len() as u64;
    let sha256_hex = crate::checkpoint::sha256_hex_bytes(clean_payload);
    if let Err(e) = write_atomic(req.output_path, clean_payload).await {
        return SegmentOutcome::FatalError(EngineError::Io(e));
    }

    SegmentOutcome::Completed {
        bytes: bytes_written,
        sha256_hex,
        http2,
    }
}

pub(crate) async fn write_atomic(target: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let part_path = part_path_for(target);
    tokio::fs::write(&part_path, data).await?;

    // Windows AV/Explorer brief file lock retry (docs/01 §3.3)
    for attempt in 0..6u32 {
        match tokio::fs::rename(&part_path, target).await {
            Ok(()) => return Ok(()),
            Err(err) if attempt < 5 && is_retryable_rename_err(&err) => {
                sleep(Duration::from_millis(10 * u64::from(attempt + 1))).await;
            }
            Err(err) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(err);
            }
        }
    }

    Ok(())
}

pub(crate) fn part_path_for(target: &Path) -> PathBuf {
    let mut os = target.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

pub(crate) fn is_retryable_rename_err(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
    ) || matches!(err.raw_os_error(), Some(32) | Some(33))
}
