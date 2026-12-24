'use strict';

(function (root) {
  const VELA_MAX_SUBTITLES = 24;
  const VELA_MAX_SUBTITLE_POOL = 40;
  const VELA_MAX_SUBTITLE_URL_LEN = 4096;
  const VELA_MAX_REJECTED_SUBS = 200;
  const VELA_SUBTITLE_EXT_RE = /\.(vtt|webvtt|srt|ttml|dfxp)(?:$|[?#])/i;
  const VELA_SUBTITLE_MIMES = new Set([
    'text/vtt',
    'text/srt',
    'application/x-subrip',
    'application/ttml+xml'
  ]);
  const VELA_SUBTITLE_NOISE_STEM_RE = /(?:^|[-_.])(thumb|thumbs|thumbnail|thumbnails|sprite|sprites|storyboard|preview|bif)(?:$|[-_.\d])/i;
  const VELA_HLS_SUB_SEG_RE = /^(?:seg|segment|chunk|frag|part|seq|filesequence|media|vtt|sub_seg|subtitle)[_-]?\d+$/i;
  const VELA_KNOWN_LANG_TOKENS = new Map([
    ['tr', 'tr'], ['tur', 'tr'], ['turkish', 'tr'],
    ['en', 'en'], ['eng', 'en'], ['english', 'en'],
    ['de', 'de'], ['deu', 'de'], ['ger', 'de'], ['german', 'de'],
    ['fr', 'fr'], ['fra', 'fr'], ['fre', 'fr'], ['french', 'fr'],
    ['es', 'es'], ['spa', 'es'], ['spanish', 'es'],
    ['it', 'it'], ['ita', 'it'], ['italian', 'it'],
    ['pt', 'pt'], ['por', 'pt'], ['portuguese', 'pt'],
    ['ru', 'ru'], ['rus', 'ru'], ['russian', 'ru'],
    ['ar', 'ar'], ['ara', 'ar'], ['arabic', 'ar'],
    ['ja', 'ja'], ['jpn', 'ja'], ['japanese', 'ja'],
    ['ko', 'ko'], ['kor', 'ko'], ['korean', 'ko'],
    ['zh', 'zh'], ['zho', 'zh'], ['chi', 'zh'], ['chinese', 'zh'],
    ['nl', 'nl'], ['nld', 'nl'], ['dut', 'nl'], ['dutch', 'nl'],
    ['pl', 'pl'], ['pol', 'pl'], ['polish', 'pl'],
    ['uk', 'uk'], ['ukr', 'uk'], ['ukrainian', 'uk'],
    ['hi', 'hi'], ['hin', 'hi'], ['hindi', 'hi'],
    ['az', 'az'], ['aze', 'az'], ['azerbaijani', 'az'],
    ['fa', 'fa'], ['fas', 'fa'], ['per', 'fa'], ['persian', 'fa']
  ]);

  function velaIsHttpUrl(rawUrl) {
    try {
      const p = new URL(String(rawUrl || '').trim()).protocol;
      return p === 'http:' || p === 'https:';
    } catch {
      return false;
    }
  }

  function velaIsSubtitleUrl(url) {
    const s = String(url || '').trim();
    return velaIsHttpUrl(s) && VELA_SUBTITLE_EXT_RE.test(s);
  }

  function velaIsSubtitleMime(mime) {
    return VELA_SUBTITLE_MIMES.has(velaNormalizeMime(mime));
  }

  function velaIsHlsSubtitleSegmentUrl(url) {
    const pathOnly = String(url || '').split(/[?#]/)[0].toLowerCase();
    if (!pathOnly.endsWith('.vtt') && !pathOnly.endsWith('.webvtt')) return false;
    const fileName = pathOnly.slice(pathOnly.lastIndexOf('/') + 1);
    const dotIdx = fileName.lastIndexOf('.');
    const stem = (dotIdx > 0 ? fileName.slice(0, dotIdx) : fileName).trim();
    if (!stem) return false;
    if (VELA_SUBTITLE_NOISE_STEM_RE.test(stem)) return true;
    if (/^\d+$/.test(stem)) {
      return (stem.length >= 2 && stem.startsWith('0')) || stem.length <= 4;
    }
    return VELA_HLS_SUB_SEG_RE.test(stem);
  }

  function velaInferSubtitleFormat(rawFormat, mime, url) {
    const pick = (v) => {
      const l = String(v || '').trim().toLowerCase();
      if (l === 'vtt' || l === 'webvtt' || l === 'text/vtt') return 'vtt';
      if (l === 'srt' || l === 'subrip' || l === 'text/srt' || l === 'application/x-subrip') return 'srt';
      if (l === 'ttml' || l === 'dfxp' || l === 'application/ttml+xml') return 'ttml';
      if (l === 'ass' || l === 'ssa') return 'ass';
      return null;
    };
    const fromArg = pick(rawFormat) || pick(velaNormalizeMime(mime));
    if (fromArg) return fromArg;
    const pathOnly = String(url || '').split(/[?#]/)[0];
    const dotIdx = pathOnly.lastIndexOf('.');
    if (dotIdx !== -1) {
      const fromExt = pick(pathOnly.slice(dotIdx + 1));
      if (fromExt) return fromExt;
    }
    return 'vtt';
  }

  function velaInferSubtitleLang(rawLang, url) {
    const explicit = String(rawLang || '').trim();
    if (explicit) return explicit;
    try {
      const parsed = new URL(String(url || ''));
      for (const key of ['lang', 'language', 'srclang', 'locale', 'sublang']) {
        const val = parsed.searchParams.get(key);
        if (val && val.trim()) return val.trim();
      }
      const fileName = parsed.pathname.slice(parsed.pathname.lastIndexOf('/') + 1);
      const dotIdx = fileName.lastIndexOf('.');
      const stem = (dotIdx > 0 ? fileName.slice(0, dotIdx) : fileName).toLowerCase();
      const tokens = stem.split(/[-_.]+/).filter(Boolean);
      for (let i = tokens.length - 1; i >= Math.max(0, tokens.length - 2); i -= 1) {
        const hit = VELA_KNOWN_LANG_TOKENS.get(tokens[i]);
        if (hit) return hit;
      }
    } catch {}
    return null;
  }

  function velaRejectSubtitle(st, rawUrl) {
    const url = String(rawUrl || '').trim();
    if (!st || !url) return false;
    if (!(st.rejectedSubtitles instanceof Set)) st.rejectedSubtitles = new Set();
    if (!(st.subtitles instanceof Map)) st.subtitles = new Map();
    const hadSub = st.subtitles.delete(url);
    const wasRejected = st.rejectedSubtitles.has(url);
    if (!wasRejected) {
      st.rejectedSubtitles.add(url);
      if (st.rejectedSubtitles.size > VELA_MAX_REJECTED_SUBS) {
        st.rejectedSubtitles.delete(st.rejectedSubtitles.values().next().value);
      }
    }
    return hadSub;
  }

  function velaUpsertSubtitle(st, entry) {
    if (!st || !entry?.url) return null;
    const url = String(entry.url).trim();
    if (!velaIsHttpUrl(url) || url.length > VELA_MAX_SUBTITLE_URL_LEN) return null;
    if (velaIsSensitiveUrl(url) || (st.pageUrl && velaIsSensitiveUrl(st.pageUrl))) return null;
    if (st.rejectedSubtitles?.has(url) || velaIsHlsSubtitleSegmentUrl(url)) return null;
    if (!(st.subtitles instanceof Map)) st.subtitles = new Map();

    const existed = st.subtitles.has(url);
    const prev = st.subtitles.get(url) || {
      url,
      lang: null,
      label: null,
      format: 'vtt',
      headers: [],
      source: 'network',
      is_forced: false,
      owners: [],
      capture_seq: 0
    };
    const nextSource = entry.source === 'track' ? 'track' : prev.source;
    const preferNewMeta = entry.source === 'track' || prev.source !== 'track';
    const inferredLang = velaInferSubtitleLang(entry.lang, url);
    const nextLang = (preferNewMeta && inferredLang) ? inferredLang : (prev.lang || inferredLang);
    const rawLabel = typeof entry.label === 'string' && entry.label.trim() ? entry.label.trim() : null;
    const nextLabel = (preferNewMeta && rawLabel) ? rawLabel : (prev.label || rawLabel);
    const nextFormat = velaInferSubtitleFormat(
      (preferNewMeta && entry.format) ? entry.format : (prev.format || entry.format),
      entry.mime_type,
      url
    );
    let mergedHdrs = velaMergeHeaders(prev.headers, st.recentHeaders?.get(url));
    mergedHdrs = velaMergeHeaders(mergedHdrs, entry.headers);
    const owners = velaAddOwner(prev.owners, entry.frame_id, entry.document_id);

    const prevSeq = st.captureSeq || 0;
    const bump = !existed || (entry.source === 'track' && prev.source !== 'track');
    if (bump) st.captureSeq = prevSeq + 1;

    st.subtitles.set(url, {
      url,
      lang: nextLang || null,
      label: nextLabel || null,
      format: nextFormat,
      headers: mergedHdrs,
      source: nextSource,
      is_forced: Boolean(prev.is_forced || entry.is_forced),
      owners,
      capture_seq: bump ? st.captureSeq : (prev.capture_seq || 0)
    });
    while (st.subtitles.size > VELA_MAX_SUBTITLE_POOL) {
      const oldestKey = st.subtitles.keys().next().value;
      if (oldestKey === undefined) break;
      st.subtitles.delete(oldestKey);
    }
    return { changed: true };
  }

  function velaSelectSubtitlesForCandidate(st, candidateItem, maxCount = VELA_MAX_SUBTITLES) {
    if (!st || !(st.subtitles instanceof Map) || st.subtitles.size === 0) return [];
    if (st.pageUrl && velaIsSensitiveUrl(st.pageUrl)) return [];
    const candFrames = new Set();
    for (const owner of candidateItem?.owners || []) {
      const fid = velaFrameId(owner?.frame_id);
      if (fid !== null) candFrames.add(fid);
    }

    const tier0 = [];
    const tier1 = [];
    const tier2 = [];
    for (const sub of st.subtitles.values()) {
      if (!sub?.url || velaIsSensitiveUrl(sub.url)) continue;
      const subFrames = (sub.owners || []).map((o) => velaFrameId(o?.frame_id)).filter((f) => f !== null);
      if (candFrames.size > 0 && subFrames.some((f) => candFrames.has(f))) {
        tier0.push(sub);
      } else if (subFrames.includes(0)) {
        tier1.push(sub);
      } else {
        tier2.push(sub);
      }
    }
    const sortSubs = (arr) => arr.sort((a, b) => {
      const trackDiff = (b.source === 'track' ? 1 : 0) - (a.source === 'track' ? 1 : 0);
      if (trackDiff !== 0) return trackDiff;
      return (b.capture_seq || 0) - (a.capture_seq || 0);
    });
    const combined = (tier0.length > 0 || tier1.length > 0)
      ? [...sortSubs(tier0), ...sortSubs(tier1)]
      : sortSubs(tier2);
    return combined.slice(0, maxCount).map((s) => ({
      url: s.url,
      lang: s.lang || null,
      label: s.label || null,
      format: s.format || 'vtt',
      headers: Array.isArray(s.headers) ? s.headers : [],
      is_forced: Boolean(s.is_forced)
    }));
  }

  root.VELA_MAX_SUBTITLES = VELA_MAX_SUBTITLES;
  root.VELA_SUBTITLE_EXT_RE = VELA_SUBTITLE_EXT_RE;
  root.VELA_SUBTITLE_MIMES = VELA_SUBTITLE_MIMES;
  root.velaIsHttpUrl = velaIsHttpUrl;
  root.velaIsSubtitleUrl = velaIsSubtitleUrl;
  root.velaIsSubtitleMime = velaIsSubtitleMime;
  root.velaIsHlsSubtitleSegmentUrl = velaIsHlsSubtitleSegmentUrl;
  root.velaInferSubtitleFormat = velaInferSubtitleFormat;
  root.velaInferSubtitleLang = velaInferSubtitleLang;
  root.velaRejectSubtitle = velaRejectSubtitle;
  root.velaUpsertSubtitle = velaUpsertSubtitle;
  root.velaSelectSubtitlesForCandidate = velaSelectSubtitlesForCandidate;

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = {
      VELA_MAX_SUBTITLES,
      VELA_SUBTITLE_EXT_RE,
      VELA_SUBTITLE_MIMES,
      velaIsHttpUrl,
      velaIsSubtitleUrl,
      velaIsSubtitleMime,
      velaIsHlsSubtitleSegmentUrl,
      velaInferSubtitleFormat,
      velaInferSubtitleLang,
      velaRejectSubtitle,
      velaUpsertSubtitle,
      velaSelectSubtitlesForCandidate
    };
  }
})(typeof globalThis !== 'undefined' ? globalThis : self);
