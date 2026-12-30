use std::path::{Path, PathBuf};

use vela_tools::paths::ToolPaths;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_tool_paths_{label}_{nanos}"));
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
fn tool_status_requires_executable_files_on_unix() {
    let tmp = TempDirGuard::new("status").expect("temp");
    let paths = ToolPaths::from_bin_dir(tmp.path().to_path_buf());
    std::fs::create_dir_all(&paths.bin_dir).expect("create bin dir");
    for tool in [&paths.yt_dlp, &paths.ffmpeg, &paths.ffprobe] {
        std::fs::write(tool, b"stub").expect("write stub tool");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let status = paths.status();
        assert!(
            !status.all_ready(),
            "files without execute permission must not be reported ready: {status:?}"
        );
        assert!(!status.yt_dlp_ready);
        assert!(!status.ffmpeg_ready);
        assert!(!status.ffprobe_ready);

        for tool in [&paths.yt_dlp, &paths.ffmpeg, &paths.ffprobe] {
            std::fs::set_permissions(tool, std::fs::Permissions::from_mode(0o755))
                .expect("chmod tool");
        }
    }

    let status = paths.status();
    assert!(status.all_ready(), "ready tools expected: {status:?}");
}
