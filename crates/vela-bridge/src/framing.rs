use std::io::{ErrorKind, Read, Write};

use vela_core::bridge::{BridgeRequest, BridgeResponse, MAX_NATIVE_MESSAGE_BYTES};

use crate::error::BridgeError;

pub fn read_frame<R: Read>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, BridgeError> {
    let mut header = [0u8; 4];
    let mut read_so_far = 0usize;
    while read_so_far < 4 {
        match reader.read(&mut header[read_so_far..]) {
            Ok(0) => {
                if read_so_far == 0 {
                    return Ok(None);
                }
                return Err(BridgeError::UnexpectedEof);
            }
            Ok(n) => read_so_far += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(BridgeError::Io(err)),
        }
    }

    let len = u32::from_le_bytes(header) as usize;
    if len == 0 {
        return Err(BridgeError::EmptyMessage);
    }
    if len > max_bytes {
        return Err(BridgeError::MessageTooLarge {
            size: len,
            limit: max_bytes,
        });
    }

    let mut payload = vec![0u8; len];
    let mut offset = 0usize;
    while offset < len {
        match reader.read(&mut payload[offset..]) {
            Ok(0) => return Err(BridgeError::UnexpectedEof),
            Ok(n) => offset += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(BridgeError::Io(err)),
        }
    }
    Ok(Some(payload))
}

pub fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), BridgeError> {
    if payload.len() > MAX_NATIVE_MESSAGE_BYTES {
        return Err(BridgeError::MessageTooLarge {
            size: payload.len(),
            limit: MAX_NATIVE_MESSAGE_BYTES,
        });
    }
    let len = u32::try_from(payload.len()).map_err(|_| BridgeError::MessageTooLarge {
        size: payload.len(),
        limit: MAX_NATIVE_MESSAGE_BYTES,
    })?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(payload)?;
    writer.flush()?;
    Ok(())
}

pub fn decode_request_frame(bytes: &[u8]) -> Result<BridgeRequest, BridgeResponse> {
    match serde_json::from_slice::<BridgeRequest>(bytes) {
        Ok(req) => Ok(req),
        Err(err) => {
            let Ok(raw_val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
                return Err(BridgeResponse::Error {
                    code: "invalid_json".to_string(),
                    message: format!("Geçersiz JSON iletisi: {err}"),
                });
            };
            if let Some(op) = raw_val
                .as_object()
                .and_then(|obj| obj.get("op"))
                .and_then(serde_json::Value::as_str)
            {
                if !matches!(op, "ping" | "analyze_candidates" | "enqueue_media") {
                    return Err(BridgeResponse::Error {
                        code: "unknown_op".to_string(),
                        message: format!("Bilinmeyen köprü işlemi: {op}"),
                    });
                }
            }
            Err(BridgeResponse::Error {
                code: "invalid_request".to_string(),
                message: format!("Geçersiz köprü isteği: {err}"),
            })
        }
    }
}

pub fn read_request<R: Read>(reader: &mut R) -> Result<Option<BridgeRequest>, BridgeError> {
    let Some(bytes) = read_frame(reader, MAX_NATIVE_MESSAGE_BYTES)? else {
        return Ok(None);
    };
    let req = serde_json::from_slice::<BridgeRequest>(&bytes)?;
    Ok(Some(req))
}

pub fn write_response<W: Write>(
    writer: &mut W,
    response: &BridgeResponse,
) -> Result<(), BridgeError> {
    let bytes = serde_json::to_vec(response)?;
    write_frame(writer, &bytes)
}
