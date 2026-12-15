use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use vela_core::types::OutputContainer;

use crate::error::ToolError;
use crate::win_job::{ProcessJob, CREATE_NO_WINDOW};

const MUX_TIMEOUT_SECS: u64 = 600;

#[derive(Debug, Clone)]
pub enum MuxInput {
    SingleFile(PathBuf),
    SegmentFiles {
        init_file: Option<PathBuf>,
        segments: Vec<PathBuf>,
    },
}

#[derive(Debug, Clone)]
pub struct MuxRequest {
    pub video: Option<MuxInput>,
    pub audio: Option<MuxInput>,
    pub subtitles: Vec<PathBuf>,
    pub output_path: PathBuf,
    pub work_dir: PathBuf,
    pub container: OutputContainer,
    pub audio_copy_ok: bool,
}

enum PreparedInput {
    File(PathBuf),
    ConcatList(PathBuf),
}

pub async fn mux_single_pass(
    ffmpeg_path: &Path,
    job: &ProcessJob,
    req: &MuxRequest,
) -> Result<PathBuf, ToolError> {
    if !ffmpeg_path.is_file() {
        return Err(ToolError::ToolMissing(format!(
            "ffmpeg.exe not found at {}",
            ffmpeg_path.display()
        )));
    }
    if let Some(parent) = req.output_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::create_dir_all(&req.work_dir).await?;

    let video_in = match &req.video {
        Some(v) => Some(prepare_input(v, &req.work_dir, "video").await?),
        None => None,
    };
    let audio_in = match &req.audio {
        Some(a) => Some(prepare_input(a, &req.work_dir, "audio").await?),
        None => None,
    };
    if video_in.is_none() && audio_in.is_none() {
        return Err(ToolError::ProcessFailed(
            "mux request has neither video nor audio input".to_string(),
        ));
    }

    let temp_out = temp_output_path(&req.output_path, req.container);
    let mut cmd = Command::new(ffmpeg_path);
    build_ffmpeg_args(
        &mut cmd,
        video_in.as_ref(),
        audio_in.as_ref(),
        &req.subtitles,
        req.container,
        req.audio_copy_ok,
        &temp_out,
    )?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let child = cmd.spawn()?;
    if let Some(pid) = child.id() {
        job.assign_pid(pid)?;
    }

    let output = tokio::time::timeout(
        Duration::from_secs(MUX_TIMEOUT_SECS),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| ToolError::Timeout {
        tool: "ffmpeg.exe".to_string(),
        secs: MUX_TIMEOUT_SECS,
    })??;

    if !output.status.success() {
        let _ = tokio::fs::remove_file(&temp_out).await;
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        tracing::error!(output = %req.output_path.display(), stderr = %stderr, "ffmpeg mux failed");
        return Err(ToolError::ProcessFailed(if stderr.is_empty() {
            format!("ffmpeg exited with {:?}", output.status.code())
        } else {
            stderr
        }));
    }

    rename_with_av_retry(&temp_out, &req.output_path).await?;
    tracing::info!(output = %req.output_path.display(), "ffmpeg mux completed");
    Ok(req.output_path.clone())
}

async fn prepare_input(
    input: &MuxInput,
    work_dir: &Path,
    label: &str,
) -> Result<PreparedInput, ToolError> {
    match input {
        MuxInput::SingleFile(path) => Ok(PreparedInput::File(path.clone())),
        MuxInput::SegmentFiles {
            init_file: Some(init),
            segments,
        } => {
            let merged_path = work_dir.join(format!("{label}.fmp4"));
            let mut out = tokio::fs::File::create(&merged_path).await?;
            copy_into(&mut out, init).await?;
            for seg in segments {
                copy_into(&mut out, seg).await?;
            }
            out.flush().await?;
            Ok(PreparedInput::File(merged_path))
        }
        MuxInput::SegmentFiles {
            init_file: None,
            segments,
        } => {
            if segments.is_empty() {
                return Err(ToolError::ProcessFailed(format!(
                    "no segments to mux for {label}"
                )));
            }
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
    }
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

fn build_ffmpeg_args(
    cmd: &mut Command,
    video_in: Option<&PreparedInput>,
    audio_in: Option<&PreparedInput>,
    subtitles: &[PathBuf],
    container: OutputContainer,
    audio_copy_ok: bool,
    temp_out: &Path,
) -> Result<(), ToolError> {
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
    let mut input_count = 0usize;
    if let Some(v) = video_in {
        append_input_args(cmd, v);
        input_count += 1;
    }
    if let Some(a) = audio_in {
        append_input_args(cmd, a);
        input_count += 1;
    }
    for sub in subtitles {
        cmd.arg("-i").arg(sub);
    }

    match container {
        OutputContainer::Mp4 | OutputContainer::Mkv => {
            match (video_in.is_some(), audio_in.is_some()) {
                (true, true) => {
                    cmd.args(["-map", "0:v:0", "-map", "1:a:0"]);
                }
                _ => {
                    cmd.args(["-map", "0"]);
                }
            }
            for idx in 0..subtitles.len() {
                cmd.args(["-map", &format!("{}:0", input_count + idx)]);
            }
            cmd.args(["-c", "copy"]);
            if container == OutputContainer::Mp4 {
                cmd.args(["-movflags", "+faststart"]);
            }
        }
        OutputContainer::M4a => {
            let audio_idx = if video_in.is_some() && audio_in.is_some() {
                1
            } else {
                0
            };
            cmd.args(["-map", &format!("{audio_idx}:a:0"), "-vn"]);
            if audio_copy_ok {
                cmd.args(["-c:a", "copy"]);
            } else {
                cmd.args(["-c:a", "aac", "-b:a", "192k"]);
            }
            cmd.args(["-movflags", "+faststart"]);
        }
        OutputContainer::Mp3 => {
            let audio_idx = if video_in.is_some() && audio_in.is_some() {
                1
            } else {
                0
            };
            cmd.args([
                "-map",
                &format!("{audio_idx}:a:0"),
                "-vn",
                "-c:a",
                "libmp3lame",
                "-q:a",
                "2",
            ]);
        }
    }

    cmd.arg(temp_out);
    Ok(())
}

fn append_input_args(cmd: &mut Command, input: &PreparedInput) {
    match input {
        PreparedInput::File(path) => {
            cmd.arg("-i").arg(path);
        }
        PreparedInput::ConcatList(list_path) => {
            cmd.args(["-f", "concat", "-safe", "0", "-i"])
                .arg(list_path);
        }
    }
}

fn temp_output_path(final_path: &Path, container: OutputContainer) -> PathBuf {
    let parent = final_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = final_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "vela".to_string());
    parent.join(format!(".vela_mux_{stem}.{}", container.extension()))
}

async fn rename_with_av_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    for attempt in 0..6u32 {
        match tokio::fs::rename(from, to).await {
            Ok(()) => return Ok(()),
            Err(e)
                if attempt < 5
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
                    ) =>
            {
                tokio::time::sleep(Duration::from_millis(20 * u64::from(attempt + 1))).await;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
