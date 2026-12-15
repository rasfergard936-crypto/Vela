use std::time::Duration;

use dash_mpd_core::{Initialization, SegmentBase, SegmentList, SegmentTemplate, SegmentTimeline};

use super::dash_template::{expand_dash_template, parse_dash_byte_range, TemplateVars};
use super::resolve_manifest_uri;
use super::types::{InitSegment, MediaPlaylist, MediaSegment};
use crate::error::CoreError;
use crate::url::SafeHttpUrl;

const MAX_DASH_SEGMENTS: usize = 50_000;

pub(crate) fn build_from_template(
    base_url: &SafeHttpUrl,
    tmpl: &SegmentTemplate,
    rep_id: &str,
    bandwidth: u64,
    period_duration: Option<Duration>,
) -> Result<MediaPlaylist, CoreError> {
    let timescale = tmpl.timescale.unwrap_or(1).max(1);
    let start_number = tmpl.startNumber.unwrap_or(1);
    let init_segment = if let Some(init_raw) = &tmpl.initialization {
        let expanded = expand_dash_template(
            init_raw,
            &TemplateVars {
                representation_id: rep_id,
                number: None,
                bandwidth: Some(bandwidth),
                time: None,
            },
        );
        Some(InitSegment {
            url: resolve_manifest_uri(base_url, &expanded)?,
            byte_range: None,
        })
    } else if let Some(init_el) = &tmpl.Initialization {
        resolve_init_element(base_url, init_el)?
    } else {
        None
    };

    let media_pattern = tmpl.media.as_deref().ok_or_else(|| {
        CoreError::ManifestParseError("SegmentTemplate missing @media".to_string())
    })?;

    let mut segments = Vec::new();
    if let Some(timeline) = &tmpl.SegmentTimeline {
        populate_timeline_segments(
            base_url,
            media_pattern,
            rep_id,
            bandwidth,
            timescale,
            start_number,
            timeline,
            period_duration,
            &mut segments,
        )?;
    } else {
        let seg_dur = tmpl
            .duration
            .filter(|d| d.is_finite() && *d > 0.0)
            .ok_or_else(|| {
                CoreError::ManifestParseError(
                    "SegmentTemplate requires SegmentTimeline or positive @duration".to_string(),
                )
            })?;
        let dur_secs = seg_dur / (timescale as f64);
        let end_number = if let Some(end) = tmpl.endNumber {
            end
        } else if let Some(total_dur) = period_duration {
            let count = (total_dur.as_secs_f64() / dur_secs).ceil().max(1.0) as u64;
            start_number.saturating_add(count.saturating_sub(1))
        } else {
            return Err(CoreError::ManifestParseError(
                "SegmentTemplate cannot determine segment count without duration".to_string(),
            ));
        };
        let count = end_number.saturating_sub(start_number).saturating_add(1) as usize;
        if count > MAX_DASH_SEGMENTS {
            return Err(CoreError::ManifestParseError(format!(
                "DASH segment count {count} exceeds limit"
            )));
        }
        for offset in 0..count {
            let num = start_number.saturating_add(offset as u64);
            let time = (offset as u64).saturating_mul(seg_dur as u64);
            let rel = expand_dash_template(
                media_pattern,
                &TemplateVars {
                    representation_id: rep_id,
                    number: Some(num),
                    bandwidth: Some(bandwidth),
                    time: Some(time),
                },
            );
            segments.push(MediaSegment {
                seq_index: offset as u64,
                url: resolve_manifest_uri(base_url, &rel)?,
                duration_secs: dur_secs as f32,
                byte_range: None,
                key: None,
                discontinuity: false,
            });
        }
    }

    Ok(MediaPlaylist {
        target_duration_secs: 4,
        media_sequence: start_number,
        init_segment,
        segments,
        has_discontinuity: false,
        is_vod_ended: true,
    })
}

#[allow(clippy::too_many_arguments)]
fn populate_timeline_segments(
    base_url: &SafeHttpUrl,
    media_pattern: &str,
    rep_id: &str,
    bandwidth: u64,
    timescale: u64,
    start_number: u64,
    timeline: &SegmentTimeline,
    period_duration: Option<Duration>,
    out: &mut Vec<MediaSegment>,
) -> Result<(), CoreError> {
    let mut cur_time: u64 = 0;
    let mut seq: u64 = 0;
    let period_ticks = period_duration.map(|d| (d.as_secs_f64() * (timescale as f64)) as u64);

    for s in &timeline.segments {
        if let Some(t) = s.t {
            cur_time = t;
        }
        let repeats = match s.r {
            Some(r) if r < 0 => {
                let total_ticks = period_ticks.ok_or_else(|| {
                    CoreError::ManifestParseError(
                        "SegmentTimeline r=-1 requires Period or MPD duration".to_string(),
                    )
                })?;
                if s.d == 0 || total_ticks <= cur_time {
                    1
                } else {
                    total_ticks.saturating_sub(cur_time).div_ceil(s.d).max(1)
                }
            }
            Some(r) => (r as u64).saturating_add(1),
            None => 1,
        };

        for _ in 0..repeats {
            if out.len() >= MAX_DASH_SEGMENTS {
                return Err(CoreError::ManifestParseError(
                    "DASH timeline segment count exceeds safety limit".to_string(),
                ));
            }
            let rel = expand_dash_template(
                media_pattern,
                &TemplateVars {
                    representation_id: rep_id,
                    number: Some(start_number.saturating_add(seq)),
                    bandwidth: Some(bandwidth),
                    time: Some(cur_time),
                },
            );
            out.push(MediaSegment {
                seq_index: seq,
                url: resolve_manifest_uri(base_url, &rel)?,
                duration_secs: (s.d as f64 / timescale as f64) as f32,
                byte_range: None,
                key: None,
                discontinuity: false,
            });
            cur_time = cur_time.saturating_add(s.d);
            seq = seq.saturating_add(1);
        }
    }
    Ok(())
}

pub(crate) fn build_from_list(
    base_url: &SafeHttpUrl,
    list: &SegmentList,
) -> Result<MediaPlaylist, CoreError> {
    if list.segment_urls.len() > MAX_DASH_SEGMENTS {
        return Err(CoreError::ManifestParseError(
            "DASH SegmentList exceeds safety limit".to_string(),
        ));
    }
    let init_segment = match &list.Initialization {
        Some(init) => resolve_init_element(base_url, init)?,
        None => None,
    };
    let timescale = list.timescale.unwrap_or(1).max(1);
    let dur_secs = list
        .duration
        .map_or(2.0, |d| (d as f64 / timescale as f64) as f32);

    let mut segments = Vec::with_capacity(list.segment_urls.len());
    for (idx, seg_url) in list.segment_urls.iter().enumerate() {
        let url = match seg_url.media.as_deref() {
            Some(m) => resolve_manifest_uri(base_url, m)?,
            None => base_url.clone(),
        };
        let byte_range = seg_url
            .mediaRange
            .as_deref()
            .map(parse_dash_byte_range)
            .transpose()?;
        segments.push(MediaSegment {
            seq_index: idx as u64,
            url,
            duration_secs: dur_secs,
            byte_range,
            key: None,
            discontinuity: false,
        });
    }

    Ok(MediaPlaylist {
        target_duration_secs: 4,
        media_sequence: 0,
        init_segment,
        segments,
        has_discontinuity: false,
        is_vod_ended: true,
    })
}

pub(crate) fn build_from_base(
    base_url: &SafeHttpUrl,
    seg_base: &SegmentBase,
    period_duration: Option<Duration>,
) -> Result<MediaPlaylist, CoreError> {
    let init_segment = match &seg_base.Initialization {
        Some(init) => resolve_init_element(base_url, init)?,
        None => None,
    };
    let mut playlist = build_single_base_playlist(base_url.clone(), period_duration);
    playlist.init_segment = init_segment;
    Ok(playlist)
}

pub(crate) fn build_single_base_playlist(
    url: SafeHttpUrl,
    period_duration: Option<Duration>,
) -> MediaPlaylist {
    let dur = period_duration.map_or(0.0, |d| d.as_secs_f32());
    MediaPlaylist {
        target_duration_secs: 4,
        media_sequence: 0,
        init_segment: None,
        segments: vec![MediaSegment {
            seq_index: 0,
            url,
            duration_secs: dur,
            byte_range: None,
            key: None,
            discontinuity: false,
        }],
        has_discontinuity: false,
        is_vod_ended: true,
    }
}

fn resolve_init_element(
    base_url: &SafeHttpUrl,
    init: &Initialization,
) -> Result<Option<InitSegment>, CoreError> {
    let url = match init.sourceURL.as_deref() {
        Some(s) => resolve_manifest_uri(base_url, s)?,
        None => base_url.clone(),
    };
    let byte_range = init
        .range
        .as_deref()
        .map(parse_dash_byte_range)
        .transpose()?;
    Ok(Some(InitSegment { url, byte_range }))
}

pub(crate) fn merge_segment_template(
    period: Option<&SegmentTemplate>,
    adapt: Option<&SegmentTemplate>,
    rep: Option<&SegmentTemplate>,
) -> Option<SegmentTemplate> {
    let all = [period, adapt, rep];
    if all.iter().all(Option::is_none) {
        return None;
    }
    let mut merged = SegmentTemplate::default();
    for src in all.into_iter().flatten() {
        if src.media.is_some() {
            merged.media = src.media.clone();
        }
        if src.initialization.is_some() {
            merged.initialization = src.initialization.clone();
        }
        if src.Initialization.is_some() {
            merged.Initialization = src.Initialization.clone();
        }
        if src.startNumber.is_some() {
            merged.startNumber = src.startNumber;
        }
        if src.endNumber.is_some() {
            merged.endNumber = src.endNumber;
        }
        if src.duration.is_some() {
            merged.duration = src.duration;
        }
        if src.timescale.is_some() {
            merged.timescale = src.timescale;
        }
        if src.SegmentTimeline.is_some() {
            merged.SegmentTimeline = src.SegmentTimeline.clone();
        }
    }
    Some(merged)
}

pub(crate) fn merge_segment_list(
    period: Option<&SegmentList>,
    adapt: Option<&SegmentList>,
    rep: Option<&SegmentList>,
) -> Option<SegmentList> {
    rep.or(adapt).or(period).cloned()
}

pub(crate) fn merge_segment_base(
    period: Option<&SegmentBase>,
    adapt: Option<&SegmentBase>,
    rep: Option<&SegmentBase>,
) -> Option<SegmentBase> {
    rep.or(adapt).or(period).cloned()
}
