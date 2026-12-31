use std::fs;
use std::sync::Barrier;

use vela_core::path::SanitizedFilename;
use vela_engine::output_path::rename_media_file;

#[test]
fn concurrent_delivery_keeps_the_right_bytes_at_each_returned_path() {
    let tmp = tempfile::tempdir().expect("output directory");
    let dir = tmp.path();
    let title = SanitizedFilename::from_raw(&"ğ🎥".repeat(60));
    for _ in 0..100 {
        let ready = Barrier::new(2);
        let paths = std::thread::scope(|scope| {
            let deliver = |name: &str| {
                let source = dir.join(format!("{name}.mp4"));
                fs::write(&source, name).expect("source");
                ready.wait();
                let dest = rename_media_file(&source, &title).expect("delivery");
                assert_eq!(fs::read_to_string(&dest).expect("content"), name);
                dest
            };
            let other = scope.spawn(move || deliver("second"));
            [deliver("first"), other.join().expect("join")]
        });
        assert_ne!(paths[0], paths[1]);
        for (path, data) in paths.iter().zip(["first", "second"]) {
            assert_eq!(fs::read_to_string(path).expect("read"), data);
            fs::remove_file(path).expect("remove");
        }
    }
}

#[test]
fn an_invalid_extension_does_not_remove_the_source() {
    let dir = tempfile::tempdir().expect("dir");
    let source = dir.path().join("original.bad-ext");
    fs::write(&source, "user").expect("source");
    assert!(rename_media_file(&source, &SanitizedFilename::from_raw("Film")).is_err());
    assert_eq!(fs::read_to_string(source).expect("original"), "user");
}

#[cfg(unix)]
#[test]
fn dangling_link_is_an_occupied_name() {
    let dir = tempfile::tempdir().expect("dir");
    let source = dir.path().join("source.mp4");
    fs::write(&source, "new").expect("source");
    let existing = dir.path().join("Film.mp4");
    std::os::unix::fs::symlink("missing", &existing).expect("symlink");
    let actual =
        rename_media_file(&source, &SanitizedFilename::from_raw("Film")).expect("delivery");
    assert_eq!(actual, dir.path().join("Film (2).mp4"));
    assert!(existing.is_symlink());
}
