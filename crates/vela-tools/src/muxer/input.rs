use std::path::{Path, PathBuf};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::error::ToolError;

use super::MuxInput;

pub(crate) enum PreparedInput {
    File(PathBuf),
    Continuous(PathBuf),
    ConcatList(PathBuf),
    HlsPlaylist(PathBuf),
}

impl PreparedInput {
    pub(crate) fn is_raw_adts(&self) -> bool {
        match self {
            Self::Continuous(path) => has_ext(path, &["ts", "aac"]),
            Self::File(path) => has_ext(path, &["aac"]),
            Self::ConcatList(_) | Self::HlsPlaylist(_) => false,
        }
    }
}

pub(crate) async fn prepare_input(
    input: &MuxInput,
    work_dir: &Path,
    label: &str,
) -> Result<PreparedInput, ToolError> {
    match input {
        MuxInput::SingleFile(path) => Ok(PreparedInput::File(path.clone())),
        MuxInput::SegmentFiles {
            init_file,
            segments,
            has_discontinuity,
        } => {
            if segments.is_empty() {
                return Err(ToolError::ProcessFailed(format!(
                    "no segments to mux for {label}"
                )));
            }
            if *has_discontinuity {
                return write_local_hls_playlist(init_file.as_deref(), segments, work_dir, label)
                    .await;
            }
            if let Some(init) = init_file {
                let merged_path = work_dir.join(format!("{label}.fmp4"));
                let mut out = tokio::fs::File::create(&merged_path).await?;
                copy_into(&mut out, init).await?;
                for seg in segments {
                    copy_into(&mut out, seg).await?;
                }
                out.flush().await?;
                return Ok(PreparedInput::File(merged_path));
            }
            match detect_segment_kind(segments).await? {
                SegmentKind::MpegTs => {
                    let merged = work_dir.join(format!("{label}.ts"));
                    merge_segment_bytes(&merged, segments).await?;
                    Ok(PreparedInput::Continuous(merged))
                }
                SegmentKind::RawAdts => {
                    let merged = work_dir.join(format!("{label}.aac"));
                    merge_segment_bytes(&merged, segments).await?;
                    Ok(PreparedInput::Continuous(merged))
                }
                SegmentKind::Other => write_concat_list(segments, work_dir, label).await,
            }
        }
    }
}

enum SegmentKind {
    MpegTs,
    RawAdts,
    Other,
}

async fn detect_segment_kind(segments: &[PathBuf]) -> std::io::Result<SegmentKind> {
    let mut saw_content = false;
    let mut all_ts = true;
    let mut all_adts = true;
    for seg in segments {
        let mut file = tokio::fs::File::open(seg).await?;
        let mut head = [0u8; 2];
        let n = file.read(&mut head).await?;
        if n == 0 {
            continue;
        }
        saw_content = true;
        if head[0] != 0x47 {
            all_ts = false;
        }
        let adts_sync = n == 2 && head[0] == 0xFF && (head[1] & 0xF6) == 0xF0;
        if !adts_sync {
            all_adts = false;
        }
        if !all_ts && !all_adts {
            break;
        }
    }
    if !saw_content {
        Ok(SegmentKind::Other)
    } else if all_ts {
        Ok(SegmentKind::MpegTs)
    } else if all_adts {
        Ok(SegmentKind::RawAdts)
    } else {
        Ok(SegmentKind::Other)
    }
}

async fn merge_segment_bytes(dst_path: &Path, segments: &[PathBuf]) -> std::io::Result<()> {
    let mut out = tokio::fs::File::create(dst_path).await?;
    for seg in segments {
        copy_into(&mut out, seg).await?;
    }
    out.flush().await
}

async fn write_concat_list(
    segments: &[PathBuf],
    work_dir: &Path,
    label: &str,
) -> Result<PreparedInput, ToolError> {
    let list_path = work_dir.join(format!("{label}_list.txt"));
    let mut text = String::new();
    for seg in segments {
        let escaped = seg
            .to_string_lossy()
            .replace('\\', "/")
            .replace('\'', "'\\''");
        text.push_str(&format!("file '{escaped}'\n"));
    }
    tokio::fs::write(&list_path, text).await?;
    Ok(PreparedInput::ConcatList(list_path))
}

async fn write_local_hls_playlist(
    init_file: Option<&Path>,
    segments: &[PathBuf],
    work_dir: &Path,
    label: &str,
) -> Result<PreparedInput, ToolError> {
    let playlist_path = work_dir.join(format!("{label}_local.m3u8"));
    let mut text = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:10\n");
    text.push_str("#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n");
    if let Some(init) = init_file {
        let init_name = format!("{label}_init.mp4");
        let mut out = tokio::fs::File::create(work_dir.join(&init_name)).await?;
        copy_into(&mut out, init).await?;
        out.flush().await?;
        text.push_str(&format!("#EXT-X-MAP:URI=\"{init_name}\"\n"));
    }
    for (idx, seg) in segments.iter().enumerate() {
        if idx > 0 {
            text.push_str("#EXT-X-DISCONTINUITY\n");
        }
        text.push_str("#EXTINF:1.0,\n");
        text.push_str(&normalized_path(seg));
        text.push('\n');
    }
    text.push_str("#EXT-X-ENDLIST\n");
    tokio::fs::write(&playlist_path, text).await?;
    Ok(PreparedInput::HlsPlaylist(playlist_path))
}

fn normalized_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn has_ext(path: &Path, exts: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| exts.iter().any(|x| ext.eq_ignore_ascii_case(x)))
}

async fn copy_into(dst: &mut tokio::fs::File, src_path: &Path) -> std::io::Result<()> {
    let mut src = tokio::fs::File::open(src_path).await?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = src.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).await?;
    }
    Ok(())
}
