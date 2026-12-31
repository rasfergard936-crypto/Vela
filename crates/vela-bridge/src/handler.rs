use std::io::{Read, Write};
use std::sync::Arc;

use uuid::Uuid;
use vela_core::bridge::{
    analyze_candidates, validate_enqueue_request, BridgeAction, BridgeRequest, BridgeResponse,
    BridgeSubtitleInput, BRIDGE_PROTOCOL_VERSION, NATIVE_HOST_NAME,
};
use vela_core::error::CoreError;
use vela_store::{NewBridgeInboxItem, Store};

use crate::error::BridgeError;
use crate::framing::{read_request, write_response};
use crate::launcher::AppLauncher;

pub struct BridgeHandler<L> {
    store: Arc<Store>,
    launcher: L,
    app_version: String,
}

impl<L: AppLauncher> BridgeHandler<L> {
    pub fn new(store: Arc<Store>, launcher: L, app_version: impl Into<String>) -> Self {
        Self {
            store,
            launcher,
            app_version: app_version.into(),
        }
    }

    pub fn handle(&self, req: BridgeRequest) -> BridgeResponse {
        match req {
            BridgeRequest::Ping => BridgeResponse::Pong {
                host_name: NATIVE_HOST_NAME.to_string(),
                protocol_version: BRIDGE_PROTOCOL_VERSION,
                app_version: self.app_version.clone(),
            },
            BridgeRequest::AnalyzeCandidates { candidates } => BridgeResponse::Analyzed {
                candidates: analyze_candidates(&candidates),
            },
            BridgeRequest::EnqueueMedia {
                source_url,
                base_url,
                page_url,
                title,
                headers,
                manifest_body,
                eme_encrypted,
                action,
                subtitles,
            } => self.handle_enqueue(
                &source_url,
                base_url.as_deref(),
                page_url.as_deref(),
                title.as_deref(),
                &headers,
                manifest_body.as_deref(),
                eme_encrypted,
                action,
                &subtitles,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_enqueue(
        &self,
        source_url: &str,
        base_url: Option<&str>,
        page_url: Option<&str>,
        title: Option<&str>,
        headers: &[(String, String)],
        manifest_body: Option<&str>,
        eme_encrypted: bool,
        action: BridgeAction,
        subtitles: &[BridgeSubtitleInput],
    ) -> BridgeResponse {
        let validated = match validate_enqueue_request(
            source_url,
            base_url,
            page_url,
            title,
            headers,
            manifest_body,
            eme_encrypted,
            action,
            subtitles,
        ) {
            Ok(v) => v,
            Err(err) => return map_core_error_response(&err),
        };

        let headers_json = match serde_json::to_string(&validated.headers) {
            Ok(j) => j,
            Err(err) => {
                return BridgeResponse::Error {
                    code: "serialization_error".to_string(),
                    message: err.to_string(),
                }
            }
        };
        let subtitles_json = match serde_json::to_string(&validated.subtitles) {
            Ok(j) => j,
            Err(err) => {
                return BridgeResponse::Error {
                    code: "serialization_error".to_string(),
                    message: err.to_string(),
                }
            }
        };

        let inbox_id = Uuid::new_v4().to_string();
        let item = NewBridgeInboxItem {
            id: inbox_id.clone(),
            source_url: validated.source_url.as_str().to_string(),
            base_url: validated.base_url.map(|u| u.as_str().to_string()),
            page_url: validated.page_url.map(|u| u.as_str().to_string()),
            title: validated.title,
            headers_json,
            subtitles_json,
            manifest_body: validated.manifest_body,
            is_drm: validated.is_drm,
            drm_reason: validated.drm_reason.clone(),
            action: validated.action,
        };

        if let Err(err) = self.store.enqueue_bridge_item(&item) {
            return BridgeResponse::Error {
                code: "store_error".to_string(),
                message: err.to_string(),
            };
        }

        let vela_launched = self.launcher.wakeup_or_launch().is_ok();
        BridgeResponse::Enqueued {
            inbox_id,
            action: validated.action,
            is_drm: validated.is_drm,
            drm_reason: validated.drm_reason,
            vela_launched,
        }
    }
}

pub fn run_message_loop<R: Read, W: Write, L: AppLauncher>(
    mut reader: R,
    mut writer: W,
    handler: &BridgeHandler<L>,
) -> Result<(), BridgeError> {
    while let Some(req) = read_request(&mut reader)? {
        let resp = handler.handle(req);
        write_response(&mut writer, &resp)?;
    }
    Ok(())
}

fn map_core_error_response(err: &CoreError) -> BridgeResponse {
    let code = match err {
        CoreError::ManifestSecurityViolation(_) => "sensitive_domain",
        CoreError::DrmProtected(_) => "drm_protected",
        CoreError::UnfinishedStream => "unfinished_stream",
        CoreError::MultipleDashPeriods => "multiple_dash_periods",
        CoreError::InvalidUrl(_) | CoreError::UnsafeScheme(_) | CoreError::MissingHost => {
            "invalid_url"
        }
        _ => "invalid_request",
    };
    BridgeResponse::Error {
        code: code.to_string(),
        message: err.to_string(),
    }
}
