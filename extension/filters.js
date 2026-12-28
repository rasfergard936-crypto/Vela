'use strict';

(function (root) {
  const VELA_MEDIA_EXT_RE = /\.(m3u8|mpd|mp4|webm|mkv|m4a|mp3)(?:$|[?#])/i;
  const VELA_MANIFEST_EXT_RE = /\.(m3u8|mpd)(?:$|[?#])/i;
  const VELA_NOISE_EXT_RE = /\.(ts|m4s|m4f|cmfv|cmfa|f4f|vtt|srt|key)(?:$|[?#])/i;
  const VELA_CMAF_SEG_STEM_RE = /(?:^|\/)(?:init(?:[_.-][^/?#]*)?|(?:seg|segment|chunk|frag|fragment)[_-]?\d+)\.(?:mp4|m4a|m4v|webm)(?:$|[?#])/i;
  const VELA_NOISE_MIMES = new Set([
    'video/mp2t',
    'video/mp2p',
    'video/iso.segment',
    'audio/mp2t'
  ]);

  function velaNormalizeMime(raw) {
    return String(raw || '').split(';')[0].trim().toLowerCase();
  }

  function velaIsNoiseUrl(url) {
    const s = String(url || '');
    return VELA_NOISE_EXT_RE.test(s) || VELA_CMAF_SEG_STEM_RE.test(s);
  }

  function velaIsNoiseMime(mime) {
    return VELA_NOISE_MIMES.has(velaNormalizeMime(mime));
  }

  function velaIsNoiseCandidate(url, mime, hasManifestBody) {
    return !hasManifestBody && (velaIsNoiseUrl(url) || velaIsNoiseMime(mime));
  }

  function velaIsManifestItem(item) {
    return Boolean(item?.manifest_body)
      || VELA_MANIFEST_EXT_RE.test(String(item?.url || ''))
      || /mpegurl|dash\+xml/i.test(String(item?.mime_type || ''));
  }

  function velaEvictOldestCandidate(itemsMap, maxSize = 40) {
    while (itemsMap.size > maxSize) {
      let victimKey = null;
      for (const [key, item] of itemsMap.entries()) {
        if (!velaIsManifestItem(item)) {
          victimKey = key;
          break;
        }
      }
      if (victimKey === null) {
        victimKey = itemsMap.keys().next().value;
      }
      if (victimKey === undefined) break;
      itemsMap.delete(victimKey);
    }
  }

  function velaCountDisplayableItems(itemsMap) {
    let count = 0;
    for (const item of itemsMap.values()) {
      const url = String(item?.url || '').trim();
      if (!url) continue;
      const hasBody = Boolean(item?.manifest_body);
      if (velaIsNoiseCandidate(url, item?.mime_type, hasBody)) continue;
      if (!hasBody && url.toLowerCase().startsWith('blob:')) continue;
      count += 1;
    }
    return count;
  }

  root.VELA_MEDIA_EXT_RE = VELA_MEDIA_EXT_RE;
  root.VELA_MANIFEST_EXT_RE = VELA_MANIFEST_EXT_RE;
  root.VELA_NOISE_EXT_RE = VELA_NOISE_EXT_RE;
  root.VELA_NOISE_MIMES = VELA_NOISE_MIMES;
  root.velaNormalizeMime = velaNormalizeMime;
  root.velaIsNoiseUrl = velaIsNoiseUrl;
  root.velaIsNoiseMime = velaIsNoiseMime;
  root.velaIsNoiseCandidate = velaIsNoiseCandidate;
  root.velaIsManifestItem = velaIsManifestItem;
  root.velaEvictOldestCandidate = velaEvictOldestCandidate;
  root.velaCountDisplayableItems = velaCountDisplayableItems;

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = {
      VELA_MEDIA_EXT_RE,
      VELA_MANIFEST_EXT_RE,
      VELA_NOISE_EXT_RE,
      VELA_NOISE_MIMES,
      velaNormalizeMime,
      velaIsNoiseUrl,
      velaIsNoiseMime,
      velaIsNoiseCandidate,
      velaIsManifestItem,
      velaEvictOldestCandidate,
      velaCountDisplayableItems
    };
  }
})(typeof globalThis !== 'undefined' ? globalThis : self);
