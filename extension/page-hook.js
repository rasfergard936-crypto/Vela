'use strict';

(() => {
  if (window.__velaHooked) return;
  window.__velaHooked = true;
  const MAX_LEN = 196608;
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

  const looksManifest = (text) => {
    if (typeof text !== 'string' || text.length === 0 || text.length > MAX_LEN) return false;
    const t = text.replace(/^\uFEFF/, '').trimStart();
    return t.startsWith('#EXTM3U') || t.startsWith('<MPD') || (t.startsWith('<?xml') && t.includes('<MPD'));
  };

  const shouldInspectFetch = (resp, absUrl) => {
    if (!resp || !resp.ok) return false;
    const rawCl = resp.headers && resp.headers.get('content-length');
    const hasValidCl = rawCl !== null && rawCl !== '';
    if (hasValidCl) {
      const cl = Number(rawCl);
      if (!Number.isFinite(cl) || cl <= 0 || cl > MAX_LEN) return false;
    }
    const rawCt = (resp.headers && resp.headers.get('content-type')) || '';
    const ct = rawCt.split(';')[0].trim().toLowerCase();
    if (!ct) return true;
    if (REJECT_CT_PREFIXES.some((p) => ct.startsWith(p)) || REJECT_CT_EXACT.has(ct)) return false;
    if (ct.includes('mpegurl') || ct.includes('dash+xml') || ct === 'text/plain' || ct === 'application/xml' || ct === 'text/xml') {
      return true;
    }
    if (MANIFEST_EXT_RE.test(absUrl)) return true;
    if (ct.startsWith('image/') || ct === 'application/octet-stream') {
      return hasValidCl;
    }
    return false;
  };

  const reportManifest = (url, baseUrl, body) => {
    if (!looksManifest(body)) return;
    emit({ kind: 'manifest', url, baseUrl, body });
  };

  const origFetch = window.fetch;
  if (typeof origFetch === 'function') {
    window.fetch = async function (...args) {
      const resp = await origFetch.apply(this, args);
      try {
        const reqUrl = typeof args[0] === 'string' ? args[0] : (args[0] && args[0].url) || '';
        const absUrl = toAbs(resp.url, reqUrl);
        if (absUrl && shouldInspectFetch(resp, absUrl)) {
          resp.clone().text().then((txt) => reportManifest(absUrl, baseUrlFor(absUrl), txt)).catch(() => {});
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
          if (typeof this.responseText !== 'string' || this.responseText.length > MAX_LEN) return;
          const absUrl = toAbs(this.responseURL, this.__velaUrl);
          if (absUrl) reportManifest(absUrl, baseUrlFor(absUrl), this.responseText);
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

  document.addEventListener('encrypted', () => emit({ kind: 'eme' }), true);
})();
