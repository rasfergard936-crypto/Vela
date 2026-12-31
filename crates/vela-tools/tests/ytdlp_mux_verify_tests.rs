use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use vela_core::types::{EngineKind, OutputContainer};
use vela_core::url::SafeHttpUrl;
use vela_tools::error::ToolError;
use vela_tools::muxer::{mux_single_pass, mux_single_pass_cancellable, MuxInput, MuxRequest};
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};
use vela_tools::win_job::ProcessJob;
use vela_tools::ytdlp::{
    build_resolve_args, detect_js_runtimes_in_dirs, parse_ytdlp_json, JsRuntimeKind,
};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_tools_mv_{label}_{nanos}"));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parses_ytdlp_json_fixture_and_rejects_drm() {
    let ok_json = br#"{
        "title": "Demo Clip",
        "duration": 95.0,
        "thumbnail": "https://i.ytimg.com/vi/xyz/hqdefault.jpg",
        "formats": [
            {
                "format_id": "137",
                "url": "https://cdn.example.com/v1080.mp4",
                "protocol": "https",
                "ext": "mp4",
                "vcodec": "avc1.640028",
                "acodec": "none",
                "height": 1080,
                "tbr": 3200.0
            },
            {
                "format_id": "140",
                "url": "https://cdn.example.com/a128.m4a",
                "protocol": "https",
                "ext": "m4a",
                "vcodec": "none",
                "acodec": "mp4a.40.2",
                "tbr": 128.0
            }
        ]
    }"#;
    let resolved = parse_ytdlp_json(ok_json).expect("parse ytdlp json");
    assert_eq!(resolved.title, "Demo Clip");
    assert_eq!(resolved.engine_kind, EngineKind::NativeDirect);
    assert_eq!(resolved.container, OutputContainer::Mp4);

    let drm_json = br#"{"title": "Locked", "has_drm": true, "formats": []}"#;
    assert!(matches!(
        parse_ytdlp_json(drm_json),
        Err(ToolError::DrmProtected(_))
    ));
}

#[tokio::test]
async fn single_pass_mux_and_fast_ffprobe_verify_under_one_second() {
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("mux_verify").expect("temp dir");
    let gen = temp.path().join("gen");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&gen).expect("gen dir");
    std::fs::create_dir_all(&work).expect("work dir");

    let mut v_segs = Vec::new();
    let mut a_segs = Vec::new();
    for i in 0..2 {
        let v_ts = gen.join(format!("v{i}.ts"));
        let st = Command::new(&paths.ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=320x180:r=24:d=1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-f",
                "mpegts",
            ])
            .arg(&v_ts)
            .status()
            .expect("run ffmpeg v");
        assert!(st.success());
        v_segs.push(v_ts);

        let a_ts = gen.join(format!("a{i}.ts"));
        let st = Command::new(&paths.ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=44100:duration=1",
                "-c:a",
                "aac",
                "-f",
                "mpegts",
            ])
            .arg(&a_ts)
            .status()
            .expect("run ffmpeg a");
        assert!(st.success());
        a_segs.push(a_ts);
    }

    let final_mp4 = temp.path().join("output.mp4");
    let muxed = mux_single_pass(
        &paths.ffmpeg,
        &job,
        &MuxRequest {
            video: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments: v_segs,
                has_discontinuity: false,
            }),
            audio: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments: a_segs,
                has_discontinuity: false,
            }),
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: final_mp4.clone(),
            work_dir: work,
            container: OutputContainer::Mp4,
            audio_copy_ok: false,
        },
    )
    .await
    .expect("mux_single_pass");

    assert_eq!(muxed, final_mp4);
    let report = verify_media_fast(
        &paths.ffprobe,
        &job,
        &final_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: None,
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify_media_fast");

    assert!(report.has_video);
    assert!(report.has_audio);
    assert!(report.duration_secs > 1.0);
    assert!(report.file_bytes > 0);
    assert!(report.elapsed < Duration::from_secs(1));

    // Corrupted file must fail verification
    let bad = temp.path().join("corrupt.mp4");
    std::fs::write(&bad, b"not a valid mp4").expect("write corrupt");
    assert!(verify_media_fast(
        &paths.ffprobe,
        &job,
        &bad,
        VerifyExpectation {
            expect_video: true,
            expect_audio: false,
            expected_duration_secs: None,
            ..VerifyExpectation::default()
        },
    )
    .await
    .is_err());
}

#[test]
fn detects_js_runtimes_in_priority_order_and_deduplicates() {
    let temp = TempDirGuard::new("js_rt").expect("temp dir");
    let empty_dir = temp.path().join("empty");
    let dir_a = temp.path().join("dir_a");
    let dir_b = temp.path().join("dir_b");
    std::fs::create_dir_all(&empty_dir).expect("empty");
    std::fs::create_dir_all(&dir_a).expect("dir_a");
    std::fs::create_dir_all(&dir_b).expect("dir_b");

    assert!(detect_js_runtimes_in_dirs(&[empty_dir]).is_empty());

    let node_a = dir_a.join(if cfg!(windows) { "node.exe" } else { "node" });
    let node_b = dir_b.join(if cfg!(windows) { "node.exe" } else { "node" });
    std::fs::write(&node_a, b"").expect("node_a");
    std::fs::write(&node_b, b"").expect("node_b");

    let only_node = detect_js_runtimes_in_dirs(&[dir_a.clone(), dir_b.clone()]);
    assert_eq!(only_node.len(), 1);
    assert_eq!(only_node[0].kind, JsRuntimeKind::Node);
    assert_eq!(only_node[0].path, node_a);

    let deno_b = dir_b.join(if cfg!(windows) { "deno.exe" } else { "deno" });
    let bun_a = dir_a.join(if cfg!(windows) { "bun.exe" } else { "bun" });
    let qjs_b = dir_b.join(if cfg!(windows) { "qjs.exe" } else { "qjs" });
    std::fs::write(&deno_b, b"").expect("deno_b");
    std::fs::write(&bun_a, b"").expect("bun_a");
    std::fs::write(&qjs_b, b"").expect("qjs_b");

    let all = detect_js_runtimes_in_dirs(&[dir_a, dir_b]);
    let kinds: Vec<JsRuntimeKind> = all.iter().map(|r| r.kind).collect();
    assert_eq!(
        kinds,
        vec![
            JsRuntimeKind::Deno,
            JsRuntimeKind::Node,
            JsRuntimeKind::Bun,
            JsRuntimeKind::QuickJs
        ]
    );
}

#[test]
fn build_resolve_args_passes_js_runtimes_and_omits_no_warnings() {
    let temp = TempDirGuard::new("ytdlp_args").expect("temp dir");
    let node_dir = temp.path().join("nodejs");
    std::fs::create_dir_all(&node_dir).expect("nodejs dir");
    let node_exe = node_dir.join(if cfg!(windows) { "node.exe" } else { "node" });
    std::fs::write(&node_exe, b"").expect("node_exe");

    let runtimes = detect_js_runtimes_in_dirs(&[node_dir]);
    let url = SafeHttpUrl::parse("https://www.youtube.com/watch?v=dQw4w9WgXcQ").expect("url");

    let args = build_resolve_args(&url, &runtimes);
    assert!(args.iter().any(|a| a == "--ignore-config"));
    assert!(!args.iter().any(|a| a == "--no-warnings"));
    assert!(args.iter().any(|a| a == "--dump-single-json"));
    assert!(args.iter().any(|a| a == "--no-playlist"));
    assert!(args.iter().any(|a| a == "--skip-download"));

    let rt_pos = args
        .iter()
        .position(|a| a == "--js-runtimes")
        .expect("--js-runtimes flag");
    let sep_pos = args.iter().position(|a| a == "--").expect("-- separator");
    assert!(rt_pos + 1 < sep_pos);
    assert_eq!(args[rt_pos + 1], format!("node:{}", node_exe.display()));
    assert_eq!(args[sep_pos + 1], url.as_str());

    let no_rt_args = build_resolve_args(&url, &[]);
    assert!(!no_rt_args.iter().any(|a| a == "--js-runtimes"));
    assert!(!no_rt_args.iter().any(|a| a == "--no-warnings"));
}

#[tokio::test]
async fn mux_single_pass_cancellable_aborts_and_cleans_temp_file() {
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("mux_cancel").expect("temp dir");
    let gen = temp.path().join("gen");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&gen).expect("gen dir");
    std::fs::create_dir_all(&work).expect("work dir");

    let sample_ts = gen.join("v.ts");
    assert!(Command::new(&paths.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=160x120:r=24:d=1",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-f",
            "mpegts",
        ])
        .arg(&sample_ts)
        .status()
        .expect("ffmpeg sample")
        .success());

    let out_mp4 = temp.path().join("cancelled.mp4");
    let (_tx, rx) = tokio::sync::watch::channel(true);
    let err = mux_single_pass_cancellable(
        &paths.ffmpeg,
        &job,
        &MuxRequest {
            video: Some(MuxInput::SingleFile(sample_ts)),
            audio: None,
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: out_mp4.clone(),
            work_dir: work,
            container: OutputContainer::Mp4,
            audio_copy_ok: false,
        },
        Some(rx),
    )
    .await
    .expect_err("pre-cancelled mux must error");
    assert!(matches!(err, ToolError::Cancelled));
    assert!(!out_mp4.exists());
    assert!(!temp.path().join(".vela_mux_cancelled.mp4").exists());
}
