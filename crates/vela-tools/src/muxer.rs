mod input;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::watch;
use vela_core::platform::FFMPEG_EXE_NAME;
use vela_core::types::OutputContainer;

use crate::error::ToolError;
use crate::paths::is_retryable_rename_err;
use crate::win_job::ProcessJob;
use input::{prepare_input, PreparedInput};

const MUX_TIMEOUT_SECS: u64 = 600;
static TEMP_MUX_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub enum MuxInput {
    SingleFile(PathBuf),
    SegmentFiles {
        init_file: Option<PathBuf>,
        segments: Vec<PathBuf>,
        has_discontinuity: bool,
    },
}

#[derive(Debug, Clone)]
pub struct MuxTrackMetadata {
    pub language_iso639_2: String,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct MuxSubtitleInput {
    pub path: PathBuf,
    pub language_iso639_2: String,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct MuxRequest {
    pub video: Option<MuxInput>,
    pub audio: Option<MuxInput>,
    pub subtitles: Vec<MuxSubtitleInput>,
    pub audio_metadata: Option<MuxTrackMetadata>,
    pub output_path: PathBuf,
    pub work_dir: PathBuf,
    pub container: OutputContainer,
    pub audio_copy_ok: bool,
}

pub async fn mux_single_pass(
    ffmpeg_path: &Path,
    job: &ProcessJob,
    req: &MuxRequest,
) -> Result<PathBuf, ToolError> {
    mux_single_pass_cancellable(ffmpeg_path, job, req, None).await
}

pub async fn mux_single_pass_cancellable(
    ffmpeg_path: &Path,
    job: &ProcessJob,
    req: &MuxRequest,
    mut cancel_rx: Option<watch::Receiver<bool>>,
) -> Result<PathBuf, ToolError> {
    if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
        return Err(ToolError::Cancelled);
    }
    if !ffmpeg_path.is_file() {
        return Err(ToolError::ToolMissing(format!(
            "{FFMPEG_EXE_NAME} not found at {}",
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
        req.audio_metadata.as_ref(),
        req.container,
        req.audio_copy_ok,
        &temp_out,
    )?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    job.configure_command(&mut cmd);

    let mut child = cmd.spawn()?;
    let child_pid = child.id();
    if let Some(pid) = child_pid {
        if let Err(err) = job.assign_pid(pid) {
            let _ = child.kill().await;
            return Err(err);
        }
    }

    let output = match cancel_rx.as_mut() {
        Some(rx) => {
            let stdout_pipe = child.stdout.take();
            let stderr_pipe = child.stderr.take();
            let stdout_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(mut s) = stdout_pipe {
                    let _ = s.read_to_end(&mut buf).await;
                }
                buf
            });
            let stderr_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(mut s) = stderr_pipe {
                    let _ = s.read_to_end(&mut buf).await;
                }
                buf
            });
            let status = tokio::select! {
                _ = wait_bool_cancel(rx) => {
                    if let Some(pid) = child_pid {
                        job.terminate_pid(pid);
                        job.release_pid(pid);
                    }
                    let _ = child.kill().await;
                    stdout_task.abort();
                    stderr_task.abort();
                    let _ = tokio::fs::remove_file(&temp_out).await;
                    return Err(ToolError::Cancelled);
                }
                res = tokio::time::timeout(
                    Duration::from_secs(MUX_TIMEOUT_SECS),
                    child.wait(),
                ) => match res {
                    Ok(wait_res) => wait_res?,
                    Err(_) => {
                        if let Some(pid) = child_pid {
                            job.terminate_pid(pid);
                            job.release_pid(pid);
                        }
                        stdout_task.abort();
                        stderr_task.abort();
                        let _ = tokio::fs::remove_file(&temp_out).await;
                        return Err(ToolError::Timeout {
                            tool: FFMPEG_EXE_NAME.to_string(),
                            secs: MUX_TIMEOUT_SECS,
                        });
                    }
                },
            };
            if let Some(pid) = child_pid {
                job.release_pid(pid);
            }
            let stdout = stdout_task.await.unwrap_or_default();
            let stderr = stderr_task.await.unwrap_or_default();
            std::process::Output {
                status,
                stdout,
                stderr,
            }
        }
        None => {
            let wait_result = tokio::time::timeout(
                Duration::from_secs(MUX_TIMEOUT_SECS),
                child.wait_with_output(),
            )
            .await;
            match wait_result {
                Ok(res) => {
                    if let Some(pid) = child_pid {
                        job.release_pid(pid);
                    }
                    res?
                }
                Err(_) => {
                    if let Some(pid) = child_pid {
                        job.terminate_pid(pid);
                        job.release_pid(pid);
                    }
                    let _ = tokio::fs::remove_file(&temp_out).await;
                    return Err(ToolError::Timeout {
                        tool: FFMPEG_EXE_NAME.to_string(),
                        secs: MUX_TIMEOUT_SECS,
                    });
                }
            }
        }
    };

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

#[allow(clippy::too_many_arguments)]
fn build_ffmpeg_args(
    cmd: &mut Command,
    video_in: Option<&PreparedInput>,
    audio_in: Option<&PreparedInput>,
    subtitles: &[MuxSubtitleInput],
    audio_metadata: Option<&MuxTrackMetadata>,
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
        cmd.arg("-i").arg(&sub.path);
    }

    match container {
        OutputContainer::Mp4 | OutputContainer::Mkv => {
            match (video_in.is_some(), audio_in.is_some()) {
                (true, true) => {
                    cmd.args(["-map", "0:v:0", "-map", "1:a:0"]);
                }
                _ => {
                    cmd.args(["-map", "0:v:0?", "-map", "0:a:0?"]);
                }
            }
            for idx in 0..subtitles.len() {
                cmd.args(["-map", &format!("{}:0", input_count + idx)]);
            }
            if video_in.is_some() {
                cmd.args(["-c:v", "copy"]);
            }
            cmd.args(["-c:a", "copy"]);
            if !subtitles.is_empty() {
                let sub_codec = if container == OutputContainer::Mp4 {
                    "mov_text"
                } else {
                    "srt"
                };
                cmd.args(["-c:s", sub_codec]);
                for (idx, sub) in subtitles.iter().enumerate() {
                    let lang = if sub.language_iso639_2.trim().is_empty() {
                        "und"
                    } else {
                        sub.language_iso639_2.trim()
                    };
                    cmd.args([&format!("-metadata:s:s:{idx}"), &format!("language={lang}")]);
                    if !sub.title.trim().is_empty() {
                        cmd.args([
                            &format!("-metadata:s:s:{idx}"),
                            &format!("title={}", sub.title.trim()),
                        ]);
                    }
                }
            }
            if container == OutputContainer::Mp4 {
                if audio_in.is_some_and(PreparedInput::is_raw_adts) {
                    cmd.args(["-bsf:a", "aac_adtstoasc"]);
                }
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
                if audio_in.is_some_and(PreparedInput::is_raw_adts) {
                    cmd.args(["-bsf:a", "aac_adtstoasc"]);
                }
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

    if let Some(meta) = audio_metadata {
        let lang = if meta.language_iso639_2.trim().is_empty() {
            "und"
        } else {
            meta.language_iso639_2.trim()
        };
        cmd.args(["-metadata:s:a:0", &format!("language={lang}")]);
        if !meta.title.trim().is_empty() {
            cmd.args(["-metadata:s:a:0", &format!("title={}", meta.title.trim())]);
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
        PreparedInput::Continuous(path) => {
            cmd.args(["-fflags", "+genpts", "-i"]).arg(path);
        }
        PreparedInput::ConcatList(list_path) => {
            cmd.args(["-f", "concat", "-safe", "0", "-i"])
                .arg(list_path);
        }
        PreparedInput::HlsPlaylist(path) => {
            cmd.args([
                "-protocol_whitelist",
                "file,crypto,data",
                "-allowed_extensions",
                "ALL",
                "-i",
            ])
            .arg(path);
        }
    }
}

fn temp_output_path(final_path: &Path, container: OutputContainer) -> PathBuf {
    let parent = final_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = final_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "vela".to_string());
    let pid = std::process::id();
    let seq = TEMP_MUX_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".vela_mux_{stem}_{pid}_{seq}.{}",
        container.extension()
    ))
}

async fn rename_with_av_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    for attempt in 0..6u32 {
        match tokio::fs::rename(from, to).await {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 5 && is_retryable_rename_err(&e) => {
                tokio::time::sleep(Duration::from_millis(20 * u64::from(attempt + 1))).await;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

async fn wait_bool_cancel(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending().await
}
