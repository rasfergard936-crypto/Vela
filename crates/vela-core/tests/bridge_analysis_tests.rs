use vela_core::bridge::{analyze_candidates, BridgeCandidateInput, CandidateKind};

fn make_input(url: &str) -> BridgeCandidateInput {
    BridgeCandidateInput {
        url: url.to_string(),
        base_url: None,
        page_url: Some("https://watch.example.com/v/1".to_string()),
        title: None,
        kind: None,
        mime_type: None,
        headers: vec![],
        manifest_body: None,
        eme_encrypted: false,
        capture_seq: 0,
    }
}

fn master_input(url: &str, height: u32, seq: u64) -> BridgeCandidateInput {
    let bw = height * 2500;
    let width = if height == 1080 { 1920 } else { 1280 };
    let mut input = make_input(url);
    input.capture_seq = seq;
    input.manifest_body = Some(format!(
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH={bw},RESOLUTION={width}x{height}\nvideo/{height}p.m3u8\n"
    ));
    input
}

#[test]
fn filters_extensionless_segment_mimes_and_segment_extensions() {
    let segment_mimes = [
        "video/mp2t",
        "video/mp2t; charset=utf-8",
        "video/mp2p",
        "video/iso.segment",
        "audio/mp2t",
    ];
    for mime in segment_mimes {
        for hint in [
            None,
            Some(CandidateKind::DirectVideo),
            Some(CandidateKind::DirectAudio),
        ] {
            let mut input = make_input("https://cdn.example.com/chunk/42");
            input.mime_type = Some(mime.to_string());
            input.kind = hint;
            let out = analyze_candidates(&[input]);
            assert!(
                out.is_empty(),
                "expected extensionless segment mime={mime:?} hint={hint:?} to be filtered, got {out:?}"
            );
        }
    }

    let segment_urls = [
        "https://cdn.example.com/seg_0001.ts",
        "https://cdn.example.com/seg_0001.ts?sig=1",
        "https://cdn.example.com/chunk.m4s#frag",
        "https://cdn.example.com/chunk.m4f",
        "https://cdn.example.com/video.cmfv",
        "https://cdn.example.com/audio.cmfa",
        "https://cdn.example.com/seg.f4f",
        "https://cdn.example.com/subs.vtt?lang=tr",
        "https://cdn.example.com/subs.srt",
        "https://cdn.example.com/enc.key",
    ];
    for url in segment_urls {
        let mut input = make_input(url);
        input.kind = Some(CandidateKind::DirectVideo);
        let out = analyze_candidates(&[input]);
        assert!(
            out.is_empty(),
            "expected segment url={url} to be filtered, got {out:?}"
        );
    }

    let mut direct_mp4 = make_input("https://cdn.example.com/stream/play");
    direct_mp4.mime_type = Some("video/mp4".to_string());
    let out = analyze_candidates(&[direct_mp4]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].kind, CandidateKind::DirectVideo);
}

#[test]
fn folds_hls_child_playlists_under_master_and_formats_audio_and_host() {
    let master_body = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"Turkish\",DEFAULT=YES,URI=\"audio/tr.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",URI=\"audio/en.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=1800000,RESOLUTION=1280x720,AUDIO=\"aud\"
video/720p.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4800000,RESOLUTION=1920x1080,AUDIO=\"aud\"
video/1080p.m3u8
";
    let child_media_body = "\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXTINF:4.0,
seg0.ts
#EXT-X-ENDLIST
";

    let mut master = make_input("https://s1.cdn-a.example.com/hls/master.m3u8");
    master.title = Some("Main Movie".to_string());
    master.manifest_body = Some(master_body.to_string());

    let mut child_1080 = make_input("https://s1.cdn-a.example.com/hls/video/1080p.m3u8");
    child_1080.manifest_body = Some(child_media_body.to_string());

    let mut child_audio_tr = make_input("https://s1.cdn-a.example.com/hls/audio/tr.m3u8");
    child_audio_tr.manifest_body = Some(child_media_body.to_string());

    let child_720_passive = make_input("https://s1.cdn-a.example.com/hls/video/720p.m3u8");

    // Case 1: single master + children folds children and includes audio count
    let single = analyze_candidates(&[
        master.clone(),
        child_1080.clone(),
        child_audio_tr.clone(),
        child_720_passive.clone(),
    ]);
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].kind, CandidateKind::HlsMaster);
    assert_eq!(single[0].summary, "1080p · HLS Master (2 varyant · 2 ses)");

    // Case 2: standalone HlsMedia without master remains visible
    let standalone = analyze_candidates(&[child_1080.clone()]);
    assert_eq!(standalone.len(), 1);
    assert_eq!(standalone[0].kind, CandidateKind::HlsMedia);

    // Case 3: multiple independent masters show host disambiguation
    let master2_body = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720
video/720p.m3u8
";
    let mut master2 = make_input("https://s2.cdn-b.example.com/hls/master.m3u8");
    master2.title = Some("Second Player".to_string());
    master2.manifest_body = Some(master2_body.to_string());
    let child2_720 = make_input("https://s2.cdn-b.example.com/hls/video/720p.m3u8");

    let multi = analyze_candidates(&[master.clone(), child_1080, master2, child2_720]);
    assert_eq!(multi.len(), 2);
    assert!(multi[0].summary.contains("s1.cdn-a.example.com"));
    assert!(multi[1].summary.contains("s2.cdn-b.example.com"));

    // Case 4: DRM detected on folded child propagates to parent master
    let mut drm_child = make_input("https://s1.cdn-a.example.com/hls/video/1080p.m3u8");
    drm_child.manifest_body = Some(
        "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k.key\"\n#EXTINF:4.0,\nseg0.ts\n".to_string(),
    );
    let folded_drm = analyze_candidates(&[master, drm_child]);
    assert_eq!(folded_drm.len(), 1);
    assert!(folded_drm[0].is_drm);
    assert!(folded_drm[0].drm_reason.is_some());
}

#[test]
fn falls_back_to_passive_on_non_drm_inline_parse_error_for_manifest_urls() {
    let mut broken_m3u8 = make_input("https://cdn.example.com/live/broken.m3u8");
    broken_m3u8.manifest_body = Some("#EXTM3U\n#EXT-X-BYTERANGE:1024\nseg.ts\n".to_string());
    let hls_out = analyze_candidates(&[broken_m3u8]);
    assert_eq!(hls_out.len(), 1);
    assert_eq!(hls_out[0].kind, CandidateKind::HlsMedia);
    assert!(!hls_out[0].has_inline_manifest);

    let mut broken_mpd = make_input("https://cdn.example.com/dash/broken.mpd");
    broken_mpd.manifest_body = Some("<MPD><broken".to_string());
    let dash_out = analyze_candidates(&[broken_mpd]);
    assert_eq!(dash_out.len(), 1);
    assert_eq!(dash_out[0].kind, CandidateKind::DashMpd);
    assert!(!dash_out[0].has_inline_manifest);

    let mut non_manifest_url = make_input("https://cdn.example.com/assets/poster.jpg");
    non_manifest_url.manifest_body = Some("#EXTM3U\n#EXT-X-BYTERANGE:1024\nseg.ts\n".to_string());
    assert!(analyze_candidates(&[non_manifest_url]).is_empty());

    let mut xxe_m3u8 = make_input("https://cdn.example.com/live/evil.m3u8");
    xxe_m3u8.manifest_body = Some("#EXTM3U\n<!DOCTYPE evil>\n#EXTINF:4.0,\nseg.ts\n".to_string());
    assert!(analyze_candidates(&[xxe_m3u8]).is_empty());

    let mut file_scheme_m3u8 = make_input("https://cdn.example.com/live/file.m3u8");
    file_scheme_m3u8.manifest_body =
        Some("#EXTM3U\n#EXTINF:4.0,\nfile:///C:/secret.ts\n".to_string());
    assert!(analyze_candidates(&[file_scheme_m3u8]).is_empty());
}

#[test]
fn newest_capture_wins_within_manifest_tier() {
    let old_1080 = master_input(
        "https://storage.diziyou.love/episodes/10328/play.m3u8",
        1080,
        1,
    );
    let new_720 = master_input(
        "https://storage.diziyou.love/episodes/10328_tr/play.m3u8",
        720,
        2,
    );

    let out_a = analyze_candidates(&[old_1080.clone(), new_720.clone()]);
    assert_eq!(out_a.len(), 2);
    assert!(out_a[0].url.ends_with("10328_tr/play.m3u8"));

    let out_b = analyze_candidates(&[new_720, old_1080.clone()]);
    assert_eq!(out_b.len(), 2);
    assert!(out_b[0].url.ends_with("10328_tr/play.m3u8"));

    let new_1080 = master_input(
        "https://storage.diziyou.love/episodes/10328_tr/play.m3u8",
        1080,
        2,
    );
    let out_same_res = analyze_candidates(&[old_1080, new_1080]);
    assert_eq!(out_same_res.len(), 2);
    assert!(out_same_res[0].url.ends_with("10328_tr/play.m3u8"));
}

#[test]
fn newer_lower_tier_cannot_outrank_manifest() {
    let master = master_input("https://cdn.example.com/episodes/10328/play.m3u8", 1080, 2);
    let mut ad_mp4 = make_input("https://ads.example.com/promo/ad.mp4");
    ad_mp4.mime_type = Some("video/mp4".to_string());
    ad_mp4.capture_seq = 5;

    let mut media_m3u8 = make_input("https://cdn.example.com/x/media.m3u8");
    media_m3u8.capture_seq = 9;

    let out = analyze_candidates(&[ad_mp4, media_m3u8, master]);
    assert_eq!(out.len(), 3);
    assert_eq!(out[0].kind, CandidateKind::HlsMaster);
    assert_eq!(out[1].kind, CandidateKind::HlsMedia);
    assert_eq!(out[2].kind, CandidateKind::DirectVideo);
}

#[test]
fn zero_capture_seq_keeps_score_order() {
    let m720 = master_input("https://a.example.com/hls/master.m3u8", 720, 0);
    let m1080 = master_input("https://z.example.com/hls/master.m3u8", 1080, 0);

    let out = analyze_candidates(&[m720, m1080]);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].url, "https://z.example.com/hls/master.m3u8");
}

#[test]
fn source_hint_hides_query_and_keeps_last_two_segments() {
    let deep =
        make_input("https://storage.diziyou.love/episodes/10328_tr/play.m3u8?t=SECRET&s=SIG#frag");
    let deep_out = analyze_candidates(&[deep]);
    assert_eq!(deep_out.len(), 1);
    let hint = deep_out[0].source_hint.as_deref().unwrap_or("");
    assert_eq!(hint, "storage.diziyou.love · .../10328_tr/play.m3u8");
    assert!(!hint.contains("SECRET") && !hint.contains('?') && !hint.contains('#'));
    assert_eq!(deep_out[0].summary, "HLS Akışı");

    let single_seg = make_input("https://cdn.example.com/play.m3u8?x=1");
    let single_out = analyze_candidates(&[single_seg]);
    assert_eq!(
        single_out[0].source_hint.as_deref(),
        Some("cdn.example.com · /play.m3u8")
    );

    let two_seg = make_input("https://cdn.example.com/hls/master.m3u8");
    let two_out = analyze_candidates(&[two_seg]);
    assert_eq!(
        two_out[0].source_hint.as_deref(),
        Some("cdn.example.com · /hls/master.m3u8")
    );

    let mut blob = master_input("blob:https://watch.example.com/abc", 1080, 1);
    blob.base_url = Some("https://cdn.example.com/v/9/master.m3u8?tok=1".to_string());
    let blob_out = analyze_candidates(&[blob]);
    assert_eq!(
        blob_out[0].source_hint.as_deref(),
        Some("cdn.example.com · .../9/master.m3u8")
    );
}

#[test]
fn merge_keeps_highest_capture_seq() {
    let url = "https://cdn.example.com/episodes/10328/play.m3u8";
    let hi = master_input(url, 1080, 7);
    let lo = master_input(url, 1080, 3);
    let other = master_input("https://cdn.example.com/episodes/other/play.m3u8", 1080, 5);

    let out_a = analyze_candidates(&[hi.clone(), lo.clone(), other.clone()]);
    assert_eq!(out_a.len(), 2);
    assert_eq!(out_a[0].url, url);
    assert_eq!(out_a[0].capture_seq, 7);

    let out_b = analyze_candidates(&[lo, hi, other]);
    assert_eq!(out_b.len(), 2);
    assert_eq!(out_b[0].url, url);
    assert_eq!(out_b[0].capture_seq, 7);
}

#[test]
fn incomplete_inline_candidates_keep_the_reason_even_for_blob_urls() {
    for (body, reason) in [
        (
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n",
            "henüz",
        ),
        (
            r#"<MPD type="static"><Period/><Period/></MPD>"#,
            "birden fazla",
        ),
    ] {
        for url in [
            "blob:https://player.example/1",
            "https://media.example/stream.jpg",
        ] {
            let mut input = make_input(url);
            input.base_url = Some("https://media.example/index".into());
            input.manifest_body = Some(body.into());
            let out = analyze_candidates(&[input]);
            assert_eq!(out.len(), 1);
            assert!(out[0].has_inline_manifest);
            assert!(!out[0].is_drm);
            assert!(out[0].summary.contains(reason), "{}", out[0].summary);
        }
    }
}
