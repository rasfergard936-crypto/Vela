#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use vela_core::types::SegmentState;
use vela_core::url::SafeHttpUrl;
use vela_store::Store;

use super::range_cdn::{BoxErr, RouteAction};

pub fn generate_hls_routes(
    ffmpeg: &Path,
    gen_dir: &Path,
    seg_count: usize,
    delay_ms: u64,
) -> Result<HashMap<String, RouteAction>, BoxErr> {
    let v_ts = gen_dir.join("v.ts");
    let a_ts = gen_dir.join("a.ts");
    let v_status = Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=320x180:r=24:d=0.5",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-f",
            "mpegts",
        ])
        .arg(&v_ts)
        .status()?;
    if !v_status.success() {
        return Err("ffmpeg video fixture failed".into());
    }
    let a_status = Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=0.5",
            "-c:a",
            "aac",
            "-f",
            "mpegts",
        ])
        .arg(&a_ts)
        .status()?;
    if !a_status.success() {
        return Err("ffmpeg audio fixture failed".into());
    }

    let v_bytes = std::fs::read(&v_ts)?;
    let a_bytes = std::fs::read(&a_ts)?;
    let mut routes = HashMap::new();
    let mut v_m3u8 = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:2\n");
    let mut a_m3u8 = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:2\n");
    for i in 0..seg_count {
        let vp = format!("/hls/v_{i}.ts");
        let ap = format!("/hls/a_{i}.ts");
        v_m3u8.push_str(&format!("#EXTINF:0.5,\n{vp}\n"));
        a_m3u8.push_str(&format!("#EXTINF:0.5,\n{ap}\n"));
        routes.insert(
            vp,
            RouteAction::Bytes {
                data: v_bytes.clone(),
                support_range: false,
                delay_ms,
            },
        );
        routes.insert(
            ap,
            RouteAction::Bytes {
                data: a_bytes.clone(),
                support_range: false,
                delay_ms,
            },
        );
    }
    v_m3u8.push_str("#EXT-X-ENDLIST\n");
    a_m3u8.push_str("#EXT-X-ENDLIST\n");
    routes.insert(
        "/hls/v.m3u8".to_string(),
        RouteAction::Bytes {
            data: v_m3u8.into_bytes(),
            support_range: false,
            delay_ms: 0,
        },
    );
    routes.insert(
        "/hls/a.m3u8".to_string(),
        RouteAction::Bytes {
            data: a_m3u8.into_bytes(),
            support_range: false,
            delay_ms: 0,
        },
    );
    routes.insert(
        "/hls/master.m3u8".to_string(),
        RouteAction::Bytes {
            data: b"#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a0\",NAME=\"Main\",DEFAULT=YES,URI=\"/hls/a.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=320x180,AUDIO=\"a0\"\n/hls/v.m3u8\n".to_vec(),
            support_range: false,
            delay_ms: 0,
        },
    );
    Ok(routes)
}

pub fn collect_done_segment_paths(store: &Store, job_id: &str) -> Vec<String> {
    let mut done_urls = Vec::new();
    let Ok(streams) = store.list_streams_for_job(job_id) else {
        return done_urls;
    };
    for stream in streams {
        let Ok(segs) = store.list_all_segments(&stream.id) else {
            continue;
        };
        for seg in segs {
            if seg.state == SegmentState::Done {
                if let Ok(u) = SafeHttpUrl::parse(&seg.url) {
                    let path = u
                        .as_str()
                        .split(&format!(":{}", u.port()))
                        .nth(1)
                        .unwrap_or("")
                        .to_string();
                    done_urls.push(path);
                }
            }
        }
    }
    done_urls
}
