'use strict';

(() => {
  if (window.__velaHooked) return;
  window.__velaHooked = true;
  const MAX_LEN = 196608;
  const MAX_SUB_LEN = 524288;
  const REJECT_CT_PREFIXES = ['video/', 'audio/', 'font/'];
  const REJECT_CT_EXACT = new Set([
    'application/wasm',
    'application/pdf',
    'application/zip',
    'text/html',
    'text/css',
    'application/json',
    'application/javascript',
    'text/javascript'
  ]);
  const MANIFEST_EXT_RE = /\.(m3u8|mpd)(?:$|[?#])/i;
  const SUBTITLE_EXT_RE = /\.(vtt|webvtt|srt|ttml|dfxp)(?:$|[?#])/i;
  const SUBTITLE_MIMES = new Set(['text/vtt', 'text/srt', 'application/x-subrip', 'application/ttml+xml']);
  const SRT_CUE_RE = /\d{1,2}:\d{2}:\d{2}[,.]\d{3}\s*-->\s*\d{1,2}:\d{2}:\d{2}[,.]\d{3}/;

  const emit = (payload) => {
    try { window.postMessage({ __velaPageHook: true, payload }, '*'); } catch {}
  };

  const toAbs = (primary, fallback) => {
    for (const raw of [primary, fallback]) {
      const s = typeof raw === 'string' ? raw.trim() : '';
      if (!s) continue;
      try { return new URL(s, location.href).href; } catch {}
    }
    return '';
  };

  const baseUrlFor = (url) => {
    try {
      if (new URL(url).protocol === 'blob:') return location.href;
    } catch {}
    return url;
  };

  const isHttpUrl = (url) => {
    try {
      const p = new URL(url).protocol;
      return p === 'http:' || p === 'https:';
    } catch {
      return false;
    }
  };

  const looksManifest = (text) => {
    if (typeof text !== 'string' || text.length === 0 || text.length > MAX_LEN) return false;
    const t = text.replace(/^\uFEFF/, '').trimStart();
    return t.startsWith('#EXTM3U') || t.startsWith('<MPD') || (t.startsWith('<?xml') && t.includes('<MPD'));
  };

  const inspectSubtitleBody = (url, text) => {
    if (!isHttpUrl(url) || typeof text !== 'string' || text.length === 0 || text.length > MAX_SUB_LEN) return;
    const head = text.replace(/^\uFEFF/, '').slice(0, 4096);
    const trimmed = head.trimStart();
    if (trimmed.startsWith('WEBVTT')) {
      if (head.includes('X-TIMESTAMP-MAP=') || head.includes('#xywh=')) {
        emit({ kind: 'subtitle_reject', url });
      } else {
        emit({ kind: 'subtitle', url, format: 'vtt', source: 'network' });
      }
      return;
    }
    if (SRT_CUE_RE.test(head)) {
      if (head.includes('#xywh=')) {
        emit({ kind: 'subtitle_reject', url });
      } else {
        emit({ kind: 'subtitle', url, format: 'srt', source: 'network' });
      }
      return;
    }
    if (trimmed.startsWith('<tt') || (trimmed.startsWith('<?xml') && head.includes('<tt'))) {
      emit({ kind: 'subtitle', url, format: 'ttml', source: 'network' });
    }
  };

  const shouldInspectFetch = (resp, absUrl) => {
    if (!resp || !resp.ok) return false;
    const rawCt = (resp.headers && resp.headers.get('content-type')) || '';
    const ct = rawCt.split(';')[0].trim().toLowerCase();
    const isSubHint = SUBTITLE_MIMES.has(ct) || SUBTITLE_EXT_RE.test(absUrl);
    const limit = isSubHint ? MAX_SUB_LEN : MAX_LEN;
    const rawCl = resp.headers && resp.headers.get('content-length');
    const hasValidCl = rawCl !== null && rawCl !== '';
    if (hasValidCl) {
      const cl = Number(rawCl);
      if (!Number.isFinite(cl) || cl <= 0 || cl > limit) return false;
    }
    if (!ct) return isSubHint || MANIFEST_EXT_RE.test(absUrl);
    if (REJECT_CT_PREFIXES.some((p) => ct.startsWith(p)) || REJECT_CT_EXACT.has(ct)) return false;
    if (isSubHint || ct.includes('mpegurl') || ct.includes('dash+xml') || ct === 'text/plain' || ct === 'application/xml' || ct === 'text/xml') {
      return true;
    }
    if (MANIFEST_EXT_RE.test(absUrl)) return true;
    if (ct.startsWith('image/') || ct === 'application/octet-stream') {
      return hasValidCl;
    }
    return false;
  };

  const readBoundedText = async (resp, limit) => {
    const body = resp && resp.body;
    if (!body || typeof body.getReader !== 'function') {
      const txt = await resp.text();
      return typeof txt === 'string' && txt.length <= limit ? txt : null;
    }
    const reader = body.getReader();
    const decoder = typeof TextDecoder === 'function' ? new TextDecoder('utf-8') : null;
    let total = 0;
    let out = '';
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        const size = value ? value.byteLength || value.length || 0 : 0;
        total += size;
        if (total > limit) {
          reader.cancel().catch(() => {});
          return null;
        }
        if (decoder && value) out += decoder.decode(value, { stream: true });
      }
      if (decoder) out += decoder.decode();
      return out;
    } catch {
      return null;
    }
  };

  const reportManifest = (url, baseUrl, body) => {
    if (!looksManifest(body)) return;
    emit({ kind: 'manifest', url, baseUrl, body });
  };

  const reportTextResponse = (url, baseUrl, body) => {
    if (looksManifest(body)) {
      emit({ kind: 'manifest', url, baseUrl, body });
      return;
    }
    inspectSubtitleBody(url, body);
  };

  const origFetch = window.fetch;
  if (typeof origFetch === 'function') {
    window.fetch = async function (...args) {
      const resp = await origFetch.apply(this, args);
      try {
        const reqUrl = typeof args[0] === 'string' ? args[0] : (args[0] && args[0].url) || '';
        const absUrl = toAbs(resp.url, reqUrl);
        if (absUrl && shouldInspectFetch(resp, absUrl)) {
          const rawCt = (resp.headers && resp.headers.get('content-type')) || '';
          const ct = rawCt.split(';')[0].trim().toLowerCase();
          const lim = (SUBTITLE_MIMES.has(ct) || SUBTITLE_EXT_RE.test(absUrl)) ? MAX_SUB_LEN : MAX_LEN;
          readBoundedText(resp.clone(), lim).then((txt) => {
            if (txt) reportTextResponse(absUrl, baseUrlFor(absUrl), txt);
          }).catch(() => {});
        }
      } catch {}
      return resp;
    };
  }

  const OrigXHR = window.XMLHttpRequest;
  if (OrigXHR && OrigXHR.prototype) {
    const origOpen = OrigXHR.prototype.open;
    const origSend = OrigXHR.prototype.send;
    OrigXHR.prototype.open = function (m, url, ...rest) {
      this.__velaUrl = typeof url === 'string' ? url : '';
      return origOpen.call(this, m, url, ...rest);
    };
    OrigXHR.prototype.send = function (...args) {
      this.addEventListener('load', () => {
        try {
          if (this.status < 200 || this.status >= 300) return;
          if (this.responseType && this.responseType !== 'text') return;
          if (typeof this.responseText !== 'string' || this.responseText.length > MAX_SUB_LEN) return;
          const absUrl = toAbs(this.responseURL, this.__velaUrl);
          if (absUrl) reportTextResponse(absUrl, baseUrlFor(absUrl), this.responseText);
        } catch {}
      });
      return origSend.apply(this, args);
    };
  }

  const origCreateObj = URL.createObjectURL;
  if (typeof origCreateObj === 'function') {
    URL.createObjectURL = function (obj) {
      const url = origCreateObj.call(this, obj);
      try {
        if (obj instanceof Blob && obj.size > 0 && obj.size <= MAX_LEN) {
          const t = (obj.type || '').toLowerCase();
          if (!t.startsWith('video/') && !t.startsWith('audio/')) {
            obj.text().then((txt) => reportManifest(url, baseUrlFor(url), txt)).catch(() => {});
          }
        }
      } catch {}
      return url;
    };
  }

  const reportTrackElement = (el) => {
    try {
      if (!el || String(el.tagName || '').toUpperCase() !== 'TRACK') return;
      const getAttr = (k) => (typeof el.getAttribute === 'function' ? el.getAttribute(k) : el[k]) || '';
      const rawSrc = el.src || getAttr('src');
      const absUrl = toAbs(rawSrc, '');
      if (!absUrl || !isHttpUrl(absUrl)) return;
      const kind = String(el.kind || getAttr('kind') || '').trim().toLowerCase();
      if (kind && kind !== 'subtitles' && kind !== 'captions') {
        emit({ kind: 'subtitle_reject', url: absUrl });
        return;
      }
      const lang = String(el.srclang || getAttr('srclang') || '').trim() || null;
      const label = String(el.label || getAttr('label') || '').trim() || null;
      emit({ kind: 'subtitle', url: absUrl, lang, label, source: 'track' });
    } catch {}
  };

  const scanTracks = (rootNode) => {
    try {
      if (!rootNode) return;
      if (String(rootNode.tagName || '').toUpperCase() === 'TRACK') reportTrackElement(rootNode);
      if (typeof rootNode.querySelectorAll === 'function') {
        for (const tr of rootNode.querySelectorAll('track')) reportTrackElement(tr);
      }
    } catch {}
  };

  let observerAttached = false;
  const attachTrackObserver = () => {
    if (observerAttached || typeof MutationObserver !== 'function' || !document.documentElement) return;
    observerAttached = true;
    try {
      const obs = new MutationObserver((mutations) => {
        for (const m of mutations) {
          if (m.type === 'attributes') reportTrackElement(m.target);
          else if (m.addedNodes) {
            for (const node of m.addedNodes) {
              if (node && (node.nodeType === undefined || node.nodeType === 1)) scanTracks(node);
            }
          }
        }
      });
      obs.observe(document.documentElement, {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ['src', 'kind', 'srclang', 'label']
      });
    } catch {}
  };

  if (typeof document !== 'undefined' && typeof document.querySelectorAll === 'function') {
    scanTracks(document);
    if (document.documentElement) {
      attachTrackObserver();
    }
    if (document.readyState === 'loading' && typeof document.addEventListener === 'function') {
      document.addEventListener('DOMContentLoaded', () => {
        scanTracks(document);
        if (!document.documentElement) return;
        attachTrackObserver();
      }, { once: true });
    }
  }

  document.addEventListener('encrypted', () => emit({ kind: 'eme' }), true);
})();
