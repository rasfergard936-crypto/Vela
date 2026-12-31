use m3u8_rs::{
    AlternativeMediaType, Key, KeyMethod as RawKeyMethod, MasterPlaylist as RawMaster,
    MediaPlaylist as RawMedia, Playlist,
};

use super::types::{
    AudioRendition, ByteRange, InitSegment, KeyMethod, MasterPlaylist, MediaPlaylist, MediaSegment,
    SegmentKey, SubtitleRendition, ValidatedManifest, VariantStream,
};
use super::{reject_xxe_directives, resolve_manifest_uri};
use crate::error::CoreError;
use crate::url::SafeHttpUrl;

#[derive(Debug, Clone)]
struct ActiveKey {
    uri: SafeHttpUrl,
    explicit_iv: Option<[u8; 16]>,
}

pub const DEFAULT_AUDIO_LANGUAGES: &[&str] = &["tr", "tur", "turkish"];

pub fn parse_hls_manifest(
    base_url: &SafeHttpUrl,
    raw: &[u8],
) -> Result<ValidatedManifest, CoreError> {
    parse_hls_manifest_with_prefs(base_url, raw, &[])
}

pub fn parse_hls_manifest_with_prefs(
    base_url: &SafeHttpUrl,
    raw: &[u8],
    preferred_languages: &[&str],
) -> Result<ValidatedManifest, CoreError> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| CoreError::ManifestParseError("manifest is not valid UTF-8".to_string()))?;
    let cleaned = text.trim_start_matches(|c: char| c == '\u{feff}' || c.is_whitespace());

    reject_xxe_directives(cleaned)?;

    match m3u8_rs::parse_playlist(cleaned.as_bytes()) {
        Ok((_rest, Playlist::MasterPlaylist(master))) => Ok(ValidatedManifest::Master(
            validate_master(base_url, master, preferred_languages)?,
        )),
        Ok((rest, Playlist::MediaPlaylist(media))) => {
            // Validate keys and URIs before reporting an unfinished presentation.
            let playlist = validate_media(base_url, media)?;
            playlist.ensure_complete()?;
            // m3u8-rs recognizes ENDLIST by prefix, even in an unrelated longer tag.
            let mut markers = cleaned
                .lines()
                .filter(|line| line.starts_with("#EXT-X-ENDLIST"));
            if !rest.is_empty()
                || markers.next() != Some("#EXT-X-ENDLIST")
                || markers.next().is_some()
            {
                return Err(CoreError::UnfinishedStream);
            }
            Ok(ValidatedManifest::Media(playlist))
        }
        Err(err) => Err(CoreError::ManifestParseError(err.to_string())),
    }
}

fn validate_master(
    base_url: &SafeHttpUrl,
    raw: RawMaster,
    preferred_languages: &[&str],
) -> Result<MasterPlaylist, CoreError> {
    for session_key in &raw.session_key {
        check_key_for_drm(&session_key.0)?;
    }
    for unknown in &raw.unknown_tags {
        if unknown.tag.eq_ignore_ascii_case("X-SESSION-KEY") {
            if let Some(rest) = &unknown.rest {
                check_raw_key_attrs_for_drm(rest)?;
            }
        }
    }

    let mut audio_renditions = Vec::new();
    let mut subtitle_renditions = Vec::new();
    for alt in raw.alternatives {
        let Some(uri) = alt.uri else { continue };
        match alt.media_type {
            AlternativeMediaType::Audio => audio_renditions.push(AudioRendition {
                url: resolve_manifest_uri(base_url, &uri)?,
                group_id: alt.group_id,
                name: alt.name,
                language: alt.language,
                is_default: alt.default || alt.autoselect,
                is_explicit_default: alt.default,
                characteristics: alt.characteristics,
                channels: alt.channels,
            }),
            AlternativeMediaType::Subtitles => subtitle_renditions.push(SubtitleRendition {
                url: resolve_manifest_uri(base_url, &uri)?,
                group_id: alt.group_id,
                name: alt.name,
                language: alt.language,
                is_default: alt.default,
                is_forced: alt.forced,
            }),
            _ => {}
        }
    }

    let mut variants = Vec::new();
    for v in raw.variants {
        if v.is_i_frame {
            continue;
        }
        let url = resolve_manifest_uri(base_url, &v.uri)?;
        let resolution = v.resolution.map(|r| {
            (
                r.width.min(u32::MAX as u64) as u32,
                r.height.min(u32::MAX as u64) as u32,
            )
        });
        let paired_audio = pair_audio_for_variant(
            v.audio.as_deref(),
            v.codecs.as_deref(),
            &audio_renditions,
            preferred_languages,
        );
        let needs_separate_audio = paired_audio.is_some();

        variants.push(VariantStream {
            url,
            bandwidth: v.bandwidth,
            resolution,
            codecs: v.codecs,
            audio_group: v.audio,
            subtitles_group: v.subtitles,
            paired_audio,
            needs_separate_audio,
        });
    }

    if variants.is_empty() {
        return Err(CoreError::ManifestParseError(
            "master playlist contains no playable variants".to_string(),
        ));
    }

    Ok(MasterPlaylist {
        variants,
        audio_renditions,
        subtitle_renditions,
    })
}

fn pair_audio_for_variant(
    audio_group: Option<&str>,
    codecs: Option<&str>,
    audio_renditions: &[AudioRendition],
    preferred_languages: &[&str],
) -> Option<AudioRendition> {
    if audio_renditions.is_empty() {
        return None;
    }

    let pick = |iter: &mut dyn Iterator<Item = &AudioRendition>| {
        iter.min_by_key(|a| {
            (
                if preferred_languages.is_empty() {
                    0
                } else {
                    audio_language_rank(a, preferred_languages).unwrap_or(usize::MAX)
                },
                !a.is_explicit_default,
                !a.is_default,
            )
        })
        .cloned()
    };

    if let Some(group) = audio_group {
        if let Some(found) = pick(&mut audio_renditions.iter().filter(|a| a.group_id == group)) {
            return Some(found);
        }
    }

    // CODECS-missing HLS fix (docs/01 §3.1): if master has separate AUDIO renditions
    // and variant lacks CODECS (or has only video codec without audio codec), pair audio.
    let has_explicit_muxed_audio = codecs.is_some_and(|c| c.contains(','));
    if codecs.is_none() || !has_explicit_muxed_audio {
        return pick(&mut audio_renditions.iter());
    }

    None
}

fn audio_language_rank(a: &AudioRendition, preferred: &[&str]) -> Option<usize> {
    let lang = a
        .language
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let primary = lang.split(['-', '_']).next().unwrap_or("");
    let name = a.name.trim().to_ascii_lowercase();
    preferred.iter().position(|p| {
        let p = p.to_ascii_lowercase();
        (!lang.is_empty() && (lang == p || primary == p)) || (!name.is_empty() && name == p)
    })
}

fn validate_media(base_url: &SafeHttpUrl, raw: RawMedia) -> Result<MediaPlaylist, CoreError> {
    let media_sequence = raw.media_sequence;
    let mut init_segment: Option<InitSegment> = None;
    let mut active_key: Option<ActiveKey> = None;
    let mut prev_range_end: Option<(String, u64)> = None;
    let mut has_discontinuity = false;
    let mut segments = Vec::with_capacity(raw.segments.len());

    for (idx, seg) in raw.segments.into_iter().enumerate() {
        if seg.discontinuity {
            has_discontinuity = true;
        }

        if let Some(map) = seg.map {
            let map_url = resolve_manifest_uri(base_url, &map.uri)?;
            let map_range = map.byte_range.map(|br| ByteRange {
                length: br.length,
                offset: br.offset.unwrap_or(0),
            });
            if init_segment.is_none() {
                init_segment = Some(InitSegment {
                    url: map_url,
                    byte_range: map_range,
                });
            }
        }

        if let Some(key) = seg.key {
            active_key = parse_active_key(base_url, &key)?;
        }
        // Workaround for m3u8-rs 6.0.1 Key::from_hashmap rejecting METHOD=NONE without IV:
        // it falls back to ExtTag { tag: "X-KEY", rest: Some("METHOD=NONE...") } in unknown_tags.
        for unknown in &seg.unknown_tags {
            if unknown.tag.eq_ignore_ascii_case("X-KEY") {
                if let Some(rest) = &unknown.rest {
                    check_raw_key_attrs_for_drm(rest)?;
                    if rest.to_ascii_uppercase().contains("METHOD=NONE") {
                        active_key = None;
                    }
                }
            }
        }

        let seq_index = media_sequence.saturating_add(idx as u64);
        let seg_url = resolve_manifest_uri(base_url, &seg.uri)?;
        let byte_range = resolve_byte_range(&seg.uri, seg.byte_range, &mut prev_range_end)?;

        let resolved_key = active_key.as_ref().map(|k| SegmentKey {
            method: KeyMethod::Aes128,
            uri: k.uri.clone(),
            iv: k
                .explicit_iv
                .unwrap_or_else(|| (seq_index as u128).to_be_bytes()),
        });

        segments.push(MediaSegment {
            seq_index,
            url: seg_url,
            duration_secs: seg.duration,
            byte_range,
            key: resolved_key,
            discontinuity: seg.discontinuity,
        });
    }

    Ok(MediaPlaylist {
        target_duration_secs: raw.target_duration,
        media_sequence,
        init_segment,
        segments,
        has_discontinuity,
        is_vod_ended: raw.end_list,
    })
}

fn resolve_byte_range(
    seg_uri: &str,
    raw_range: Option<m3u8_rs::ByteRange>,
    prev_range_end: &mut Option<(String, u64)>,
) -> Result<Option<ByteRange>, CoreError> {
    let Some(br) = raw_range else {
        return Ok(None);
    };

    let offset = match br.offset {
        Some(off) => off,
        None => match prev_range_end {
            Some((prev_uri, end)) if prev_uri == seg_uri => *end,
            _ => {
                return Err(CoreError::ManifestParseError(
                    "EXT-X-BYTERANGE without offset requires prior sub-range on same URI"
                        .to_string(),
                ));
            }
        },
    };

    *prev_range_end = Some((seg_uri.to_string(), offset.saturating_add(br.length)));
    Ok(Some(ByteRange {
        length: br.length,
        offset,
    }))
}

fn parse_active_key(base_url: &SafeHttpUrl, key: &Key) -> Result<Option<ActiveKey>, CoreError> {
    check_key_for_drm(key)?;

    match key.method {
        RawKeyMethod::None => Ok(None),
        RawKeyMethod::AES128 => {
            let raw_uri = key.uri.as_deref().ok_or_else(|| {
                CoreError::ManifestParseError("AES-128 EXT-X-KEY missing URI".to_string())
            })?;
            let uri = resolve_manifest_uri(base_url, raw_uri)?;
            let explicit_iv = key.iv.as_deref().map(parse_hex_iv).transpose()?;
            Ok(Some(ActiveKey { uri, explicit_iv }))
        }
        RawKeyMethod::SampleAES | RawKeyMethod::Other(_) => Err(CoreError::DrmProtected(format!(
            "unsupported encrypted key method: {}",
            key.method
        ))),
    }
}

fn check_key_for_drm(key: &Key) -> Result<(), CoreError> {
    if matches!(key.method, RawKeyMethod::SampleAES) {
        return Err(CoreError::DrmProtected("SAMPLE-AES encryption".to_string()));
    }
    if let RawKeyMethod::Other(ref method) = key.method {
        let upper = method.to_ascii_uppercase();
        if upper.contains("SAMPLE-AES") || upper.contains("CENC") || upper.contains("CBCS") {
            return Err(CoreError::DrmProtected(format!("DRM method {method}")));
        }
    }

    if let Some(uri) = &key.uri {
        if uri.trim().to_ascii_lowercase().starts_with("skd://") {
            return Err(CoreError::DrmProtected(
                "FairPlay skd:// key URI".to_string(),
            ));
        }
    }

    if let Some(fmt) = &key.keyformat {
        let lower = fmt.to_ascii_lowercase();
        if lower.contains("edef8ba9-79d6-4ace-a3c8-27dcd51d21ed")
            || lower.contains("9a04f079-9840-4286-ab92-e65be0885f95")
            || lower.contains("com.apple.streamingkeydelivery")
            || lower.contains("urn:uuid:")
        {
            return Err(CoreError::DrmProtected(format!("DRM KEYFORMAT {fmt}")));
        }
    }

    Ok(())
}

fn check_raw_key_attrs_for_drm(attrs: &str) -> Result<(), CoreError> {
    let lower = attrs.to_ascii_lowercase();
    if lower.contains("sample-aes")
        || lower.contains("cenc")
        || lower.contains("cbcs")
        || lower.contains("skd://")
        || lower.contains("edef8ba9-79d6-4ace-a3c8-27dcd51d21ed")
        || lower.contains("9a04f079-9840-4286-ab92-e65be0885f95")
        || lower.contains("com.apple.streamingkeydelivery")
        || lower.contains("urn:uuid:")
    {
        return Err(CoreError::DrmProtected(format!("DRM key tag: {attrs}")));
    }
    Ok(())
}

fn parse_hex_iv(raw: &str) -> Result<[u8; 16], CoreError> {
    let hex = raw
        .trim()
        .strip_prefix("0x")
        .or_else(|| raw.trim().strip_prefix("0X"))
        .ok_or_else(|| CoreError::InvalidIv(format!("IV must start with 0x: {raw}")))?;

    if hex.len() != 32 {
        return Err(CoreError::InvalidIv(format!(
            "IV must be 32 hex chars, got {}",
            hex.len()
        )));
    }

    let mut out = [0u8; 16];
    let (chunks, _) = hex.as_bytes().as_chunks::<2>();
    for (i, chunk) in chunks.iter().enumerate() {
        let s = std::str::from_utf8(chunk)
            .map_err(|_| CoreError::InvalidIv("non-UTF8 IV".to_string()))?;
        out[i] = u8::from_str_radix(s, 16)
            .map_err(|_| CoreError::InvalidIv(format!("invalid hex byte `{s}`")))?;
    }
    Ok(out)
}
