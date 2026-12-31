use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use vela_core::mp4_layout::{self, Layout};
use vela_core::segment_probe::looks_like_text_error_body;
use vela_tools::verifier::check_mp4_packets;

use crate::error::EngineError;
use crate::pipeline_types::{FetchedMedia, PipelineContext};
use crate::rate_control::check_stop;

pub(crate) async fn validate(
    ctx: &PipelineContext,
    media: FetchedMedia,
) -> Result<FetchedMedia, EngineError> {
    match &media {
        FetchedMedia::Files {
            video_file,
            audio_file,
            ..
        } => {
            for path in video_file.iter().chain(audio_file) {
                check_file(ctx, path).await?;
            }
        }
        FetchedMedia::AlreadyMuxed { file_path, .. } => check_file(ctx, file_path).await?,
        FetchedMedia::Segments { .. } => {} // Validated before committing each segment.
    }
    Ok(media)
}

async fn check_file(ctx: &PipelineContext, path: &Path) -> Result<(), EngineError> {
    check_stop(&ctx.stop_rx)?;
    let input = path.to_owned();
    let layout = tokio::task::spawn_blocking(move || inspect_file(&input))
        .await
        .map_err(io::Error::other)??;
    check_stop(&ctx.stop_rx)?;
    match layout {
        Layout::Complete | Layout::Other => Ok(()),
        Layout::OpenEnded => {
            let valid = check_mp4_packets(&ctx.tools.ffprobe, &ctx.process_job, path).await?;
            check_stop(&ctx.stop_rx)?;
            if valid {
                Ok(())
            } else {
                Err(EngineError::IncompleteMedia)
            }
        }
        _ => Err(EngineError::IncompleteMedia),
    }
}

fn inspect_file(path: &Path) -> io::Result<Layout> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut first = [0; 16 * 1024];
    let prefix = &mut first[..len.min(16 * 1024) as usize];
    file.read_exact(prefix)?;
    if prefix.is_empty() || looks_like_text_error_body(prefix) {
        return Ok(Layout::Invalid);
    }
    mp4_layout::inspect(len, |at, bytes| {
        if at + bytes.len() as u64 <= prefix.len() as u64 {
            let start = at as usize;
            bytes.copy_from_slice(&prefix[start..start + bytes.len()]);
            return Ok(());
        }
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(bytes)
    })
}
