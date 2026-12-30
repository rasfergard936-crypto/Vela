use std::path::{Path, PathBuf};

use tokio::sync::watch;
use vela_tools::error::ToolError;
use vela_tools::win_job::ProcessJob;
use vela_tools::ytdlp_update::{
    build_update_args, parse_ytdlp_update_output, update_ytdlp, YtdlpUpdateProgress,
};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_ytdlp_upd_{label}_{nanos}"));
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
fn build_update_args_returns_self_update_flag() {
    assert_eq!(
        build_update_args(),
        vec!["--ignore-config".to_string(), "-U".to_string()]
    );
}

#[test]
fn parse_ytdlp_update_output_handles_up_to_date_updated_and_failure() {
    let up_to_date = "Current version: stable@2026.03.13 from yt-dlp/yt-dlp\n\
                      Latest version: stable@2026.03.13 from yt-dlp/yt-dlp\n\
                      yt-dlp is up to date (stable@2026.03.13 from yt-dlp/yt-dlp)\n";
    let res = parse_ytdlp_update_output(up_to_date, "", true).expect("parse up to date");
    assert!(!res.updated);
    assert!(res.already_up_to_date);
    assert_eq!(
        res.previous_version.as_deref(),
        Some("stable@2026.03.13 from yt-dlp/yt-dlp")
    );
    assert_eq!(
        res.current_version.as_deref(),
        Some("stable@2026.03.13 from yt-dlp/yt-dlp")
    );

    let updated_out = "Current version: stable@2026.01.01\n\
                       Latest version: stable@2026.03.13\n\
                       Updating to stable@2026.03.13 ...\n\
                       Updated yt-dlp to stable@2026.03.13\n";
    let res2 = parse_ytdlp_update_output(updated_out, "", true).expect("parse updated");
    assert!(res2.updated);
    assert!(!res2.already_up_to_date);
    assert_eq!(res2.previous_version.as_deref(), Some("stable@2026.01.01"));
    assert_eq!(res2.current_version.as_deref(), Some("stable@2026.03.13"));

    let err = parse_ytdlp_update_output("", "ERROR: unable to download update", false)
        .expect_err("failed exit");
    assert!(matches!(err, ToolError::ProcessFailed(_)));
}

#[tokio::test]
async fn update_ytdlp_rejects_missing_binary() {
    let job = ProcessJob::new().expect("job");
    let missing = std::env::temp_dir().join(format!(
        "vela_nonexistent_yt_dlp_update{}",
        vela_core::platform::EXE_SUFFIX
    ));
    let err = update_ytdlp(&missing, &job, None)
        .await
        .expect_err("missing tool");
    assert!(matches!(err, ToolError::ToolMissing(_)));
}

#[cfg(unix)]
#[tokio::test]
async fn update_ytdlp_runs_under_process_job_and_streams_progress() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDirGuard::new("mock_sh").expect("temp dir");
    let script = temp.path().join("mock-ytdlp");
    std::fs::write(
        &script,
        "#!/bin/sh\necho 'Current version: stable@2026.03.13'\necho 'Latest version: stable@2026.03.13'\necho 'yt-dlp is up to date (stable@2026.03.13)'\n",
    )
    .expect("write script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("chmod script");

    let job = ProcessJob::new().expect("job");
    let (tx, mut rx) = watch::channel(YtdlpUpdateProgress::default());

    let res = update_ytdlp(&script, &job, Some(&tx))
        .await
        .expect("run mock update");
    assert!(res.already_up_to_date);
    assert!(!res.updated);
    assert_eq!(res.current_version.as_deref(), Some("stable@2026.03.13"));

    let final_prog = rx.borrow_and_update().clone();
    assert!(final_prog.done);
    assert!(!final_prog.message.is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn update_ytdlp_runs_under_process_job_and_streams_progress() {
    let temp = TempDirGuard::new("mock_cmd").expect("temp dir");
    let script = temp.path().join("mock-ytdlp.cmd");
    std::fs::write(
        &script,
        "@echo off\r\necho Current version: stable@2026.03.13\r\necho Latest version: stable@2026.03.13\r\necho yt-dlp is up to date (stable@2026.03.13)\r\n",
    )
    .expect("write cmd");

    let job = ProcessJob::new().expect("job");
    let (tx, mut rx) = watch::channel(YtdlpUpdateProgress::default());

    let res = update_ytdlp(&script, &job, Some(&tx))
        .await
        .expect("run mock update");
    assert!(res.already_up_to_date);
    assert!(!res.updated);
    assert_eq!(res.current_version.as_deref(), Some("stable@2026.03.13"));

    let final_prog = rx.borrow_and_update().clone();
    assert!(final_prog.done);
    assert!(!final_prog.message.is_empty());
}
