use std::io::Read;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use flate2::read::{GzDecoder, ZlibDecoder};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_ENCODING, RANGE};
use reqwest::{Certificate, Client, Response};
use tokio::sync::watch;
use vela_core::url::{
    is_private_or_local_host, is_private_or_local_ip, SafeHttpUrl, ScopedHeaders,
};

use crate::direct_io::cancellable_sleep;
use crate::error::EngineError;
use crate::rate_control::{check_stop, StopSignal};

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MAX_DECOMPRESSED_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct HttpClientConfig {
    pub extra_root_certs_der: Vec<Vec<u8>>,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub scoped_headers: Option<ScopedHeaders>,
    pub allow_private_network: bool,
}

impl Default for HttpClientConfig {
    fn default() -> Self {
        Self {
            extra_root_certs_der: Vec::new(),
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(30),
            scoped_headers: None,
            allow_private_network: true,
        }
    }
}

impl HttpClientConfig {
    pub fn production() -> Self {
        Self {
            allow_private_network: false,
            ..Self::default()
        }
    }
}

struct SafeDnsResolver;

impl Resolve for SafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str().to_string();
            if is_private_or_local_host(&host) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("blocked private/local host: {host}"),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    format!("host resolved to no addresses: {host}"),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &addrs {
                if is_private_or_local_ip(addr.ip()) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("blocked private/local resolved IP {} for {host}", addr.ip()),
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

pub fn build_http_client(config: &HttpClientConfig) -> Result<Client, EngineError> {
    let mut builder = Client::builder()
        .use_rustls_tls()
        .user_agent(DEFAULT_USER_AGENT)
        .http2_adaptive_window(true)
        .pool_max_idle_per_host(8)
        .connect_timeout(config.connect_timeout)
        .read_timeout(config.read_timeout)
        .redirect(reqwest::redirect::Policy::none());

    if !config.allow_private_network {
        builder = builder.dns_resolver(Arc::new(SafeDnsResolver));
    }

    for der in &config.extra_root_certs_der {
        let cert = Certificate::from_der(der)?;
        builder = builder.add_root_certificate(cert);
    }

    Ok(builder.build()?)
}

pub async fn get_with_scoped_redirects(
    client: &Client,
    url: &SafeHttpUrl,
    scoped_headers: Option<&ScopedHeaders>,
    byte_range: Option<(u64, u64)>,
) -> Result<Response, EngineError> {
    let (resp, _final_url) =
        get_with_scoped_redirects_resolved(client, url, scoped_headers, byte_range).await?;
    Ok(resp)
}

pub async fn get_with_scoped_redirects_resolved(
    client: &Client,
    url: &SafeHttpUrl,
    scoped_headers: Option<&ScopedHeaders>,
    byte_range: Option<(u64, u64)>,
) -> Result<(Response, SafeHttpUrl), EngineError> {
    get_with_scoped_redirects_with_policy(client, url, scoped_headers, byte_range, true).await
}

pub async fn get_with_scoped_redirects_with_policy(
    client: &Client,
    url: &SafeHttpUrl,
    scoped_headers: Option<&ScopedHeaders>,
    byte_range: Option<(u64, u64)>,
    allow_private_network: bool,
) -> Result<(Response, SafeHttpUrl), EngineError> {
    const MAX_REDIRECTS: usize = 5;
    let mut current = url.clone();

    for _ in 0..=MAX_REDIRECTS {
        if !allow_private_network {
            current.ensure_public_network()?;
        }
        let mut req = client.get(current.as_str());

        if let Some((start, length)) = byte_range {
            if length > 0 {
                let end = start.saturating_add(length).saturating_sub(1);
                req = req.header(RANGE, format!("bytes={start}-{end}"));
            }
        }

        if let Some(scoped) = scoped_headers {
            let mut header_map = HeaderMap::new();
            for (name, value) in scoped.headers_for(&current) {
                if let (Ok(h_name), Ok(h_val)) =
                    (HeaderName::from_str(&name), HeaderValue::from_str(&value))
                {
                    header_map.insert(h_name, h_val);
                }
            }
            req = req.headers(header_map);
        }

        let resp = req.send().await?;
        if resp.status().is_redirection() {
            if let Some(location) = resp.headers().get(reqwest::header::LOCATION) {
                let loc_str = location.to_str().map_err(|_| {
                    EngineError::StreamAborted("non-UTF8 redirect Location header".to_string())
                })?;
                current = current.resolve(loc_str)?;
                continue;
            }
        }
        return Ok((resp, current));
    }

    Err(EngineError::StreamAborted(format!(
        "exceeded {MAX_REDIRECTS} redirects for {url}"
    )))
}

pub fn parse_retry_after(headers: &HeaderMap, max_secs: u64) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let trimmed = raw.trim();
    let max_clamped = max_secs.max(1);
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(secs.clamp(1, max_clamped)));
    }
    let target = httpdate::parse_http_date(trimmed).ok()?;
    let delta = target.duration_since(SystemTime::now()).ok()?;
    Some(Duration::from_secs(delta.as_secs().clamp(1, max_clamped)))
}

pub(crate) struct FetchedManifest {
    pub(crate) final_url: SafeHttpUrl,
    pub(crate) bytes: Vec<u8>,
}

pub(crate) async fn fetch_manifest_bytes_with_retry_policy(
    client: &Client,
    url: &SafeHttpUrl,
    scoped: Option<&ScopedHeaders>,
    max_retry_after_secs: u64,
    stop_rx: Option<&watch::Receiver<StopSignal>>,
    allow_private_network: bool,
) -> Result<FetchedManifest, EngineError> {
    const MAX_ATTEMPTS: u32 = 5;
    for attempt in 0..MAX_ATTEMPTS {
        if let Some(rx) = stop_rx {
            check_stop(rx)?;
        }
        let (resp, final_url) = match get_with_scoped_redirects_with_policy(
            client,
            url,
            scoped,
            None,
            allow_private_network,
        )
        .await
        {
            Ok(pair) => pair,
            Err(EngineError::Http(err)) if attempt + 1 < MAX_ATTEMPTS => {
                sleep_retry_delay(Duration::from_millis(250 * u64::from(attempt + 1)), stop_rx)
                    .await?;
                let _ = err;
                continue;
            }
            Err(err) => return Err(err),
        };
        let status = resp.status();
        if status.as_u16() == 429 || status.as_u16() == 503 || status.is_server_error() {
            if attempt + 1 < MAX_ATTEMPTS {
                let delay = parse_retry_after(resp.headers(), max_retry_after_secs)
                    .unwrap_or_else(|| Duration::from_secs(u64::from(attempt + 1)));
                sleep_retry_delay(delay, stop_rx).await?;
                continue;
            }
            if status.as_u16() == 429 || status.as_u16() == 503 {
                return Err(EngineError::RateLimitExhausted {
                    url: url.to_string(),
                });
            }
        }
        if !status.is_success() {
            return Err(EngineError::HttpStatus {
                status: status.as_u16(),
                url: url.to_string(),
            });
        }
        let content_encoding = resp
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_ascii_lowercase());
        let raw_bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(err) if attempt + 1 < MAX_ATTEMPTS => {
                sleep_retry_delay(Duration::from_millis(250 * u64::from(attempt + 1)), stop_rx)
                    .await?;
                let _ = err;
                continue;
            }
            Err(err) => return Err(EngineError::Http(err)),
        };
        let bytes = decode_manifest_bytes(raw_bytes.as_ref(), content_encoding.as_deref())?;
        return Ok(FetchedManifest { final_url, bytes });
    }
    Err(EngineError::RateLimitExhausted {
        url: url.to_string(),
    })
}

async fn sleep_retry_delay(
    delay: Duration,
    stop_rx: Option<&watch::Receiver<StopSignal>>,
) -> Result<(), EngineError> {
    if let Some(rx) = stop_rx {
        cancellable_sleep(delay, rx).await
    } else {
        tokio::time::sleep(delay).await;
        Ok(())
    }
}

fn decode_manifest_bytes(
    raw: &[u8],
    content_encoding: Option<&str>,
) -> Result<Vec<u8>, EngineError> {
    match content_encoding {
        Some("gzip" | "x-gzip") => read_bounded(GzDecoder::new(raw)),
        Some("deflate") => read_bounded(ZlibDecoder::new(raw)),
        _ => {
            if raw.len() as u64 > MAX_DECOMPRESSED_MANIFEST_BYTES {
                return Err(EngineError::StreamAborted(
                    "manifest exceeds maximum allowed size".to_string(),
                ));
            }
            Ok(raw.to_vec())
        }
    }
}

fn read_bounded<R: Read>(decoder: R) -> Result<Vec<u8>, EngineError> {
    let mut out = Vec::new();
    let mut limited = decoder.take(MAX_DECOMPRESSED_MANIFEST_BYTES + 1);
    limited.read_to_end(&mut out).map_err(|e| {
        EngineError::StreamAborted(format!("failed to decompress manifest payload: {e}"))
    })?;
    if out.len() as u64 > MAX_DECOMPRESSED_MANIFEST_BYTES {
        return Err(EngineError::StreamAborted(
            "decompressed manifest exceeds maximum allowed size".to_string(),
        ));
    }
    Ok(out)
}
