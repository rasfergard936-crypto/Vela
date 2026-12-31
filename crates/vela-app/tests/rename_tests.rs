#![allow(clippy::expect_used)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use vela_app::rename::rename_persisted_job;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile};
use vela_store::models::NewJobRecord;
use vela_store::Store;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_rename_{label}_{nanos}"));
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

fn insert_completed_job(store: &Store, out_dir: &Path, id: &str, title: &str, file: &Path) {
    let job = NewJobRecord {
        id: id.to_string(),
        source_url: "https://example.com/v.mp4".to_string(),
        title: title.to_string(),
        thumbnail_url: None,
        output_dir: out_dir.to_string_lossy().into_owned(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "best".to_string(),
        engine_kind: EngineKind::NativeDirect,
        duration_sec: Some(10.0),
    };
    store.insert_job(&job).expect("insert job");
    store
        .update_job_state(
            id,
            &JobState::Completed {
                output_path: file.to_path_buf(),
                total_bytes: 9,
            },
            9,
            9,
            100.0,
        )
        .expect("complete job");
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn rename_does_not_overwrite_case_variant_file_or_steal_its_sidecar() {
    let tmp = TempDirGuard::new("case").expect("temp");
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("mkdir out");

    let job_file = out_dir.join("Clip.mp4");
    let other_file = out_dir.join("clip.mp4");
    std::fs::write(&job_file, b"job-bytes").expect("write job");
    std::fs::write(&other_file, b"other-bytes").expect("write other");
    let job_srt = out_dir.join("Clip.tr.srt");
    let other_srt = out_dir.join("clip.tr.srt");
    std::fs::write(&job_srt, b"job-srt").expect("write job srt");
    std::fs::write(&other_srt, b"other-srt").expect("write other srt");

    let store = Store::open_in_memory().expect("store");
    insert_completed_job(&store, &out_dir, "j-case", "Clip", &job_file);

    let updated = rename_persisted_job(&store, &HashSet::new(), "j-case", "clip").expect("rename");
    let new_path = PathBuf::from(updated.output_path.expect("new output path"));

    assert_eq!(
        new_path.file_name().and_then(|n| n.to_str()),
        Some("clip (2).mp4")
    );
    assert_eq!(
        std::fs::read(&other_file).expect("read other file"),
        b"other-bytes",
        "case-variant file must not be overwritten"
    );
    assert_eq!(
        std::fs::read(&new_path).expect("read renamed file"),
        b"job-bytes"
    );
    assert!(!job_file.exists());
    assert!(
        out_dir.join("clip (2).tr.srt").is_file(),
        "renamed job sidecar must follow the new stem"
    );
    assert_eq!(
        std::fs::read(&other_srt).expect("read other srt"),
        b"other-srt",
        "case-variant sidecar must not be moved"
    );
}

#[test]
fn rename_with_unicode_title_does_not_panic_while_stripping_extension() {
    let tmp = TempDirGuard::new("unicode").expect("temp");
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("mkdir out");

    let job_file = out_dir.join("Old Clip.mp4");
    std::fs::write(&job_file, b"job-bytes").expect("write job");

    let store = Store::open_in_memory().expect("store");
    insert_completed_job(&store, &out_dir, "j-unicode", "Old Clip", &job_file);

    let updated =
        rename_persisted_job(&store, &HashSet::new(), "j-unicode", "éaé").expect("rename");
    let new_path = PathBuf::from(updated.output_path.expect("new output path"));
    assert_eq!(
        new_path.file_name().and_then(|n| n.to_str()),
        Some("éaé.mp4")
    );
    assert!(new_path.is_file());
    assert!(!job_file.exists());
}

#[test]
fn rename_preserves_occupied_subtitle_destinations() {
    let temp = TempDirGuard::new("occupied_subs").expect("temp");
    let dir = temp.path();
    let source = dir.join("Old.mp4");
    std::fs::write(&source, b"video").expect("video");
    let store = Store::open_in_memory().expect("db");
    insert_completed_job(&store, dir, "sub", "Old", &source);
    for ext in ["srt", "vtt"] {
        std::fs::write(dir.join(format!("Old.tr.{ext}")), b"new").expect("source");
        std::fs::write(dir.join(format!("Film.tr.{ext}")), b"original").expect("existing");
    }
    rename_persisted_job(&store, &HashSet::new(), "sub", "Film").expect("rename");
    for ext in ["srt", "vtt"] {
        assert_eq!(
            std::fs::read(dir.join(format!("Film.tr.{ext}"))).expect("unchanged"),
            b"original"
        );
        assert_eq!(
            std::fs::read(dir.join(format!("Film.tr_1.{ext}"))).expect("renamed"),
            b"new"
        );
    }
}
