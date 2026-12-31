use std::io::{Read, Write};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use uuid::Uuid;
use vela_core::bridge::{
    analyze_candidates, canonical_enqueue_payload, validate_enqueue_input, BridgeEnqueueInput,
    BridgeRequest, BridgeResponse, BRIDGE_PROTOCOL_VERSION, MAX_NATIVE_MESSAGE_BYTES,
    NATIVE_HOST_NAME,
};
use vela_core::error::CoreError;
use vela_store::{BridgeInboxStatus, IdempotentEnqueueOutcome, NewBridgeInboxItem, Store};

use crate::error::BridgeError;
use crate::framing::{decode_request_frame, read_frame, write_response};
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
                request_id,
            } => self.handle_enqueue(BridgeEnqueueInput {
                source_url: &source_url,
                base_url: base_url.as_deref(),
                page_url: page_url.as_deref(),
                title: title.as_deref(),
                headers: &headers,
                manifest_body: manifest_body.as_deref(),
                eme_encrypted,
                action,
                subtitles: &subtitles,
                request_id: request_id.as_deref(),
            }),
        }
    }

    fn handle_enqueue(&self, input: BridgeEnqueueInput<'_>) -> BridgeResponse {
        let validated = match validate_enqueue_input(input) {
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

        let payload_hash = format!(
            "{:x}",
            Sha256::digest(canonical_enqueue_payload(&validated).as_bytes())
        );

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
            request_id: validated.request_id,
            payload_hash: Some(payload_hash),
        };

        match self.store.enqueue_bridge_item_idempotent(&item) {
            Ok(IdempotentEnqueueOutcome::Inserted) => {
                let vela_launched = self.launcher.wakeup_or_launch().is_ok();
                BridgeResponse::Enqueued {
                    inbox_id,
                    action: validated.action,
                    is_drm: validated.is_drm,
                    drm_reason: validated.drm_reason,
                    vela_launched,
                }
            }
            Ok(IdempotentEnqueueOutcome::Existing(rec)) => {
                let vela_launched = if rec.status == BridgeInboxStatus::Pending {
                    self.launcher.wakeup_or_launch().is_ok()
                } else {
                    true
                };
                BridgeResponse::Enqueued {
                    inbox_id: rec.id,
                    action: rec.action,
                    is_drm: rec.is_drm,
                    drm_reason: rec.drm_reason,
                    vela_launched,
                }
            }
            Ok(IdempotentEnqueueOutcome::Conflict) => BridgeResponse::Error {
                code: "request_id_conflict".to_string(),
                message: "Aynı istek kimliği farklı bir medya içeriğiyle tekrar kullanılamaz."
                    .to_string(),
            },
            Err(err) => BridgeResponse::Error {
                code: "store_error".to_string(),
                message: err.to_string(),
            },
        }
    }
}

pub fn run_message_loop<R: Read, W: Write, L: AppLauncher>(
    mut reader: R,
    mut writer: W,
    handler: &BridgeHandler<L>,
) -> Result<(), BridgeError> {
    while let Some(frame) = read_frame(&mut reader, MAX_NATIVE_MESSAGE_BYTES)? {
        let resp = match decode_request_frame(&frame) {
            Ok(req) => handler.handle(req),
            Err(err_resp) => err_resp,
        };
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
