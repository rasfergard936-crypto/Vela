use vela_core::error::CoreError;
use vela_core::url::{Origin, SafeHttpUrl, ScopedHeaders};

#[test]
fn accepts_valid_http_and_https_urls_and_extracts_origin() {
    let https_url =
        SafeHttpUrl::parse("https://cdn.example.com/live/master.m3u8?token=abc").unwrap();
    assert_eq!(https_url.scheme(), "https");
    assert_eq!(https_url.host(), "cdn.example.com");
    assert_eq!(https_url.port(), 443);
    assert_eq!(
        https_url.origin(),
        Origin {
            scheme: "https".to_string(),
            host: "cdn.example.com".to_string(),
            port: 443,
        }
    );

    let http_url = SafeHttpUrl::parse("http://127.0.0.1:8443/seg.ts").unwrap();
    assert_eq!(http_url.scheme(), "http");
    assert_eq!(http_url.host(), "127.0.0.1");
    assert_eq!(http_url.port(), 8443);

    let default_http = SafeHttpUrl::parse("http://example.com/a.mp4").unwrap();
    assert_eq!(default_http.port(), 80);
}

#[test]
fn rejects_dangerous_schemes_control_chars_and_local_paths() {
    let rejected = [
        "file:///C:/Windows/System32/cmd.exe",
        "concat:a.ts|b.ts",
        "pipe:0",
        "fd:1",
        "ftp://example.com/video.mp4",
        "data:text/plain;base64,SGVsbG8=",
        "javascript:alert(1)",
        "blob:https://example.com/uuid",
        r"C:\Users\test\seg.ts",
        r"\\fileserver\share\seg.ts",
        "https://example.com/bad\r\nHeader: evil",
        "https://example.com/bad\0null",
        "https://:8080/missing-host",
        "https://",
        "not a url",
    ];

    for raw in rejected {
        let err = SafeHttpUrl::parse(raw).unwrap_err();
        assert!(
            matches!(
                err,
                CoreError::UnsafeScheme(_)
                    | CoreError::ForbiddenControlChar
                    | CoreError::MissingHost
                    | CoreError::InvalidUrl(_)
            ),
            "unexpected error for {raw:?}: {err:?}"
        );
    }
}

#[test]
fn resolves_relative_references_and_rejects_dangerous_targets() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/streams/hd/playlist.m3u8").unwrap();

    let rel = base.resolve("seg_001.ts").unwrap();
    assert_eq!(
        rel.as_str(),
        "https://cdn.example.com/streams/hd/seg_001.ts"
    );

    let parent = base.resolve("../keys/aes.key").unwrap();
    assert_eq!(
        parent.as_str(),
        "https://cdn.example.com/streams/keys/aes.key"
    );

    let abs_path = base.resolve("/root/seg.ts").unwrap();
    assert_eq!(abs_path.as_str(), "https://cdn.example.com/root/seg.ts");

    let proto_rel = base.resolve("//media.other.com/a.ts").unwrap();
    assert_eq!(proto_rel.as_str(), "https://media.other.com/a.ts");

    let dangerous = [
        "file:///etc/passwd",
        "concat:seg1.ts|seg2.ts",
        "pipe:0",
        r"C:\evil.ts",
        r"\\unc\share\a.ts",
        "seg\r\n.ts",
    ];
    for raw in dangerous {
        assert!(
            base.resolve(raw).is_err(),
            "expected resolve({raw:?}) to fail"
        );
    }
}

#[test]
fn scoped_headers_isolate_auth_and_cookies_by_exact_origin() {
    let primary = SafeHttpUrl::parse("https://api.example.com/manifest.m3u8").unwrap();
    let same_origin_seg = SafeHttpUrl::parse("https://api.example.com:443/seg/1.ts").unwrap();
    let other_host = SafeHttpUrl::parse("https://cdn.other.com/seg/1.ts").unwrap();
    let other_port = SafeHttpUrl::parse("https://api.example.com:8443/seg/1.ts").unwrap();
    let downgrade_http = SafeHttpUrl::parse("http://api.example.com/seg/1.ts").unwrap();

    let scoped = ScopedHeaders::new(primary.origin())
        .with_sensitive("Authorization", "Bearer secret-token")
        .with_sensitive("Cookie", "sid=12345")
        .with_public("User-Agent", "Vela/0.1");

    let same_headers = scoped.headers_for(&same_origin_seg);
    assert_eq!(same_headers.len(), 3);
    assert!(same_headers
        .iter()
        .any(|(k, v)| k == "Authorization" && v == "Bearer secret-token"));
    assert!(same_headers
        .iter()
        .any(|(k, v)| k == "Cookie" && v == "sid=12345"));

    for foreign in [&other_host, &other_port, &downgrade_http] {
        let headers = scoped.headers_for(foreign);
        assert_eq!(headers.len(), 1, "leaked sensitive headers to {foreign}");
        assert_eq!(headers[0].0, "User-Agent");
    }
}

#[test]
fn scoped_headers_from_pairs_keeps_api_keys_and_tokens_origin_scoped() {
    use vela_core::media_types::scoped_headers_from_pairs;

    let origin_url = SafeHttpUrl::parse("https://origin-a.test/video.m3u8").unwrap();
    let other_cdn = SafeHttpUrl::parse("https://cdn-b.test/seg1.ts").unwrap();
    let scoped = scoped_headers_from_pairs(
        &origin_url,
        &[
            ("X-Api-Key".to_string(), "secret-1".to_string()),
            ("X-Auth-Token".to_string(), "secret-2".to_string()),
            ("X-Access-Token".to_string(), "secret-3".to_string()),
            ("X-CSRF-Token".to_string(), "secret-4".to_string()),
            ("X-Session-Token".to_string(), "secret-5".to_string()),
            ("Referer".to_string(), "https://origin-a.test/".to_string()),
        ],
    );

    let same_headers = scoped.headers_for(&origin_url);
    assert_eq!(same_headers.len(), 6);

    let foreign_headers = scoped.headers_for(&other_cdn);
    assert_eq!(
        foreign_headers,
        vec![("Referer".to_string(), "https://origin-a.test/".to_string())]
    );
}

#[test]
fn ssrf_helpers_block_private_loopback_link_local_and_allow_public() {
    use std::net::IpAddr;
    use vela_core::url::{is_private_or_local_host, is_private_or_local_ip};

    for blocked_ip in [
        "127.0.0.1",
        "127.255.255.254",
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "::1",
        "::ffff:127.0.0.1",
        "fe80::1",
        "fc00::1",
        "fd12:3456::1",
        "::",
    ] {
        let ip: IpAddr = blocked_ip.parse().expect("valid ip");
        assert!(
            is_private_or_local_ip(ip),
            "expected IP {blocked_ip} to be blocked"
        );
    }

    for public_ip in [
        "1.1.1.1",
        "8.8.8.8",
        "172.32.0.1",
        "100.128.0.1",
        "2606:4700::1111",
    ] {
        let ip: IpAddr = public_ip.parse().expect("valid ip");
        assert!(
            !is_private_or_local_ip(ip),
            "expected public IP {public_ip} to be allowed"
        );
    }

    for blocked_host in [
        "localhost",
        "LOCALHOST",
        "foo.localhost",
        "127.0.0.1",
        "::1",
        "[::1]",
        "192.168.1.10",
        "169.254.169.254",
        "metadata.google.internal",
        "metadata.google.internal.",
    ] {
        assert!(
            is_private_or_local_host(blocked_host),
            "expected host {blocked_host} to be blocked"
        );
    }

    for public_host in [
        "example.com",
        "cdn.cloudflare.net",
        "1.1.1.1",
        "2606:4700::1111",
    ] {
        assert!(
            !is_private_or_local_host(public_host),
            "expected public host {public_host} to be allowed"
        );
    }

    let local_url = SafeHttpUrl::parse("http://127.0.0.1:8080/m.m3u8").expect("parse");
    assert!(local_url.is_private_or_local());
    assert!(matches!(
        local_url.ensure_public_network(),
        Err(CoreError::ManifestSecurityViolation(_))
    ));

    let pub_url = SafeHttpUrl::parse("https://cdn.example.com/m.m3u8").expect("parse");
    assert!(!pub_url.is_private_or_local());
    assert!(pub_url.ensure_public_network().is_ok());
}
