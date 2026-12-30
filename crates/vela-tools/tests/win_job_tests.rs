#[cfg(windows)]
mod windows_job {
    use std::os::windows::io::AsHandle;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use vela_tools::win_job::{ProcessJob, CREATE_NO_WINDOW};

    #[test]
    fn dropping_process_job_terminates_assigned_child_process() {
        use std::os::windows::process::CommandExt;

        let job = ProcessJob::new().expect("create job object");
        let mut child = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn sleeping child");

        job.assign_handle(child.as_handle())
            .expect("assign child to job");

        // Child must still be running right after assignment
        assert!(child.try_wait().expect("try_wait").is_none());

        drop(job);

        let deadline = Instant::now() + Duration::from_secs(3);
        let exited = loop {
            if let Some(status) = child.try_wait().expect("try_wait after drop") {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                break None;
            }
            std::thread::sleep(Duration::from_millis(25));
        };

        assert!(
            exited.is_some(),
            "child process was not terminated when ProcessJob dropped"
        );
    }
}

#[cfg(unix)]
mod unix_job {
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use vela_tools::win_job::ProcessJob;

    #[test]
    fn dropping_process_job_kills_process_group_started_for_child() {
        let job = ProcessJob::new().expect("create process job");
        // `sh -c` spawns a grandchild sleep; killing only the shell would leave it behind.
        let mut child = Command::new("sh")
            .args(["-c", "sleep 30 & wait"])
            .process_group(0)
            .spawn()
            .expect("spawn sleeping shell");
        let pid = child.id();

        job.assign_pid(pid).expect("assign pid");
        assert!(child.try_wait().expect("try_wait").is_none());

        drop(job);

        let deadline = Instant::now() + Duration::from_secs(3);
        let exited = loop {
            if let Some(status) = child.try_wait().expect("try_wait after drop") {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                break None;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        assert!(
            exited.is_some(),
            "child process was not terminated when ProcessJob dropped"
        );
    }
}

#[test]
fn normalize_explorer_path_strips_verbatim_prefix_and_rejects_unc() {
    use std::path::Path;
    use vela_tools::paths::normalize_explorer_path;

    assert_eq!(
        normalize_explorer_path(Path::new(r"\\?\C:\Users\Halil\file.mp4")).expect("verbatim"),
        Path::new(r"C:\Users\Halil\file.mp4")
    );
    assert_eq!(
        normalize_explorer_path(Path::new(r"C:\Users\Halil\file.mp4")).expect("normal"),
        Path::new(r"C:\Users\Halil\file.mp4")
    );
    assert!(normalize_explorer_path(Path::new(r"\\?\UNC\server\share\f.mp4")).is_err());
}

#[cfg(unix)]
#[test]
fn normalize_explorer_path_allows_quotes_in_unix_filenames() {
    use std::path::Path;
    use vela_tools::paths::normalize_explorer_path;

    let quoted = Path::new("/tmp/Vela \"Kopya\"");
    assert_eq!(
        normalize_explorer_path(quoted).expect("quoted unix path should be allowed"),
        quoted
    );
}
