use std::str::FromStr;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, RANGE};
use reqwest::{Certificate, Client, Response};
use tokio::sync::watch;
use vela_core::url::{SafeHttpUrl, ScopedHeaders};

use crate::direct_io::cancellable_sleep;
use crate::error::EngineError;
use crate::rate_control::{check_stop, StopSignal};

#[derive(Debug, Clone)]
pub struct HttpClientConfig {
    pub extra_root_certs_der: Vec<Vec<u8>>,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub scoped_headers: Option<ScopedHeaders>,
}

impl Default for HttpClientConfig {
    fn default() -> Self {
        Self {
            extra_root_certs_der: Vec::new(),
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(30),
            scoped_headers: None,
        }
    }
}

pub fn build_http_client(config: &HttpClientConfig) -> Result<Client, EngineError> {
    let mut builder = Client::builder()
        .use_rustls_tls()
        .http2_adaptive_window(true)
        .pool_max_idle_per_host(8)
        .connect_timeout(config.connect_timeout)
        .read_timeout(config.read_timeout)
        .redirect(reqwest::redirect::Policy::none());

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
    const MAX_REDIRECTS: usize = 5;
    let mut current = url.clone();

    for _ in 0..=MAX_REDIRECTS {
        let mut req = client.get(current.as_str());

        if let Some((start, length)) = byte_range {
            if length > 0 {
                let end = start.saturating_add(length).saturating_sub(1);
                req = req.header(RANGE, format!("bytes={start}-{end}"));
            }
        }

        if let Some(scoped) = scoped_headers {
            for (name, value) in scoped.headers_for(&current) {
                if let (Ok(h_name), Ok(h_val)) =
                    (HeaderName::from_str(&name), HeaderValue::from_str(&value))
                {
                    req = req.header(h_name, h_val);
                }
            }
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
    let secs = raw.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(secs.clamp(1, max_secs.max(1))))
}

pub(crate) struct FetchedManifest {
    pub(crate) final_url: SafeHttpUrl,
    pub(crate) bytes: Vec<u8>,
}

pub(crate) async fn fetch_manifest_bytes_with_retry(
    client: &Client,
    url: &SafeHttpUrl,
    scoped: Option<&ScopedHeaders>,
    max_retry_after_secs: u64,
    stop_rx: Option<&watch::Receiver<StopSignal>>,
) -> Result<FetchedManifest, EngineError> {
    const MAX_ATTEMPTS: u32 = 5;
    for attempt in 0..MAX_ATTEMPTS {
        if let Some(rx) = stop_rx {
            check_stop(rx)?;
        }
        let (resp, final_url) =
            get_with_scoped_redirects_resolved(client, url, scoped, None).await?;
        let status = resp.status();
        if status.as_u16() == 429 || status.as_u16() == 503 || status.is_server_error() {
            if attempt + 1 < MAX_ATTEMPTS {
                let delay = parse_retry_after(resp.headers(), max_retry_after_secs)
                    .unwrap_or_else(|| Duration::from_secs(u64::from(attempt + 1)));
                if let Some(rx) = stop_rx {
                    cancellable_sleep(delay, rx).await?;
                } else {
                    tokio::time::sleep(delay).await;
                }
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
        let bytes = resp.bytes().await?.to_vec();
        return Ok(FetchedManifest { final_url, bytes });
    }
    Err(EngineError::RateLimitExhausted {
        url: url.to_string(),
    })
}
