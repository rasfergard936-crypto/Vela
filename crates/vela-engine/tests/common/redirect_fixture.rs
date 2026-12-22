#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use crate::common::range_cdn::RouteAction;

pub const AUTH_VALUE: &str = "Bearer origin-a-secret";
pub const COOKIE_VALUE: &str = "session=origin-a-cookie";
pub const USER_AGENT_VALUE: &str = "VelaHeaderScopeTest/1.0";

pub fn sensitive_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), AUTH_VALUE.to_string()),
        ("Cookie".to_string(), COOKIE_VALUE.to_string()),
        ("User-Agent".to_string(), USER_AGENT_VALUE.to_string()),
    ]
}

pub fn generate_fmp4_dash_routes(
    ffmpeg: &Path,
    gen_dir: &Path,
    delay_ms: u64,
) -> Result<HashMap<String, RouteAction>, Box<dyn std::error::Error + Send + Sync>> {
    let v_src = gen_dir.join("v_src.mp4");
    let a_src = gen_dir.join("a_src.mp4");
    if !Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=320x180:r=24:d=4",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "12",
            "-keyint_min",
            "12",
        ])
        .arg(&v_src)
        .status()?
        .success()
    {
        return Err("ffmpeg video fixture failed".into());
    }
    if !Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=4",
            "-c:a",
            "aac",
        ])
        .arg(&a_src)
        .status()?
        .success()
    {
        return Err("ffmpeg audio fixture failed".into());
    }
    let dash_out = gen_dir.join("dash");
    std::fs::create_dir_all(&dash_out)?;
    let mpd_path = dash_out.join("manifest.mpd");
    if !Command::new(ffmpeg)
        .current_dir(&dash_out)
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&v_src)
        .arg("-i")
        .arg(&a_src)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c",
            "copy",
            "-seg_duration",
            "0.5",
            "-init_seg_name",
            "init_$RepresentationID$.m4s",
            "-media_seg_name",
            "chunk_$RepresentationID$_$Number%05d$.m4s",
            "-use_template",
            "1",
            "-use_timeline",
            "1",
            "-f",
            "dash",
        ])
        .arg(&mpd_path)
        .status()?
        .success()
    {
        return Err("ffmpeg dash fixture failed".into());
    }
    let mut routes = HashMap::new();
    for entry in std::fs::read_dir(&dash_out)? {
        let entry = entry?;
        if entry.path().is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            routes.insert(
                format!("/dash/{name}"),
                RouteAction::Bytes {
                    data: std::fs::read(entry.path())?,
                    support_range: false,
                    delay_ms,
                },
            );
        }
    }
    Ok(routes)
}
