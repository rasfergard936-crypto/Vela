use std::ffi::OsStr;
use std::path::PathBuf;

use vela_core::platform::resolve_vela_data_dir;

#[cfg(windows)]
#[test]
fn resolves_data_dir_from_localappdata_on_windows() {
    let dir = resolve_vela_data_dir(
        Some(OsStr::new(r"C:\Users\Halil\AppData\Local")),
        None,
        None,
    );
    assert_eq!(
        dir,
        Some(PathBuf::from(r"C:\Users\Halil\AppData\Local").join("Vela"))
    );
    assert_eq!(
        resolve_vela_data_dir(None, None, Some(OsStr::new(r"C:\Users\Halil"))),
        None
    );
}

#[cfg(unix)]
#[test]
fn resolves_data_dir_from_xdg_data_home_or_home_on_unix() {
    use vela_core::platform::resolve_xdg_config_home;

    assert_eq!(
        resolve_vela_data_dir(
            None,
            Some(OsStr::new("/tmp/xdg-data")),
            Some(OsStr::new("/home/halil"))
        ),
        Some(PathBuf::from("/tmp/xdg-data").join("Vela"))
    );
    // Relative XDG_DATA_HOME must be ignored per XDG Base Directory spec.
    assert_eq!(
        resolve_vela_data_dir(
            Some(OsStr::new(r"C:\Users\Halil\AppData\Local")),
            Some(OsStr::new("relative/data")),
            Some(OsStr::new("/home/halil"))
        ),
        Some(
            PathBuf::from("/home/halil")
                .join(".local")
                .join("share")
                .join("Vela")
        )
    );
    assert_eq!(
        resolve_vela_data_dir(None, Some(OsStr::new("")), None),
        None
    );

    assert_eq!(
        resolve_xdg_config_home(
            Some(OsStr::new("/tmp/xdg-config")),
            Some(OsStr::new("/home/halil"))
        ),
        Some(PathBuf::from("/tmp/xdg-config"))
    );
    assert_eq!(
        resolve_xdg_config_home(
            Some(OsStr::new("relative/config")),
            Some(OsStr::new("/home/halil"))
        ),
        Some(PathBuf::from("/home/halil").join(".config"))
    );
    assert_eq!(resolve_xdg_config_home(None, None), None);

    use vela_core::platform::parse_xdg_download_dir;
    let sample =
        "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/İndirilenler\"\n";
    assert_eq!(
        parse_xdg_download_dir(sample, Some(OsStr::new("/home/halil"))),
        Some(PathBuf::from("/home/halil/İndirilenler"))
    );
    assert_eq!(
        parse_xdg_download_dir("XDG_DOWNLOAD_DIR=\"/srv/downloads\"\n", None),
        Some(PathBuf::from("/srv/downloads"))
    );
    assert_eq!(
        parse_xdg_download_dir(
            "XDG_DOWNLOAD_DIR=\"relative/dir\"\n",
            Some(OsStr::new("/home/halil"))
        ),
        None
    );
    assert_eq!(
        parse_xdg_download_dir("XDG_DOWNLOAD_DIR=\"$HOME/Downloads\"\n", None),
        None
    );
    // `$HOME` must match a whole path prefix, not just any string starting with it.
    assert_eq!(
        parse_xdg_download_dir(
            "XDG_DOWNLOAD_DIR=\"$HOMELESS/x\"\n",
            Some(OsStr::new("/home/halil"))
        ),
        None
    );
}
