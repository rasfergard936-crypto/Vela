'use strict';

(() => {
  if (window.__velaHooked) return;
  window.__velaHooked = true;
  const MAX_LEN = 196608;
  const blobUrls = new WeakMap();

  const emit = (payload) => {
    try { window.postMessage({ __velaPageHook: true, payload }, '*'); } catch {}
  };

  const looksManifest = (text) => {
    if (typeof text !== 'string' || text.length === 0 || text.length > MAX_LEN) return false;
    const t = text.replace(/^\uFEFF/, '').trimStart();
    return t.startsWith('#EXTM3U') || t.startsWith('<MPD') || (t.startsWith('<?xml') && t.includes('<MPD'));
  };

  const reportManifest = (url, baseUrl, body) => {
    if (!looksManifest(body)) return;
    emit({ kind: 'manifest', url: String(url || baseUrl || ''), baseUrl: String(baseUrl || url || ''), body });
  };

  const origFetch = window.fetch;
  if (typeof origFetch === 'function') {
    window.fetch = async function (...args) {
      const resp = await origFetch.apply(this, args);
      try {
        const ct = (resp.headers.get('content-type') || '').toLowerCase();
        if (!ct.startsWith('video/') && !ct.startsWith('audio/')) {
          const reqUrl = typeof args[0] === 'string' ? args[0] : (args[0] && args[0].url) || '';
          resp.clone().text().then((txt) => reportManifest(reqUrl || resp.url, resp.url || reqUrl, txt)).catch(() => {});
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
          if (this.responseType && this.responseType !== 'text') return;
          reportManifest(this.__velaUrl || this.responseURL, this.responseURL || this.__velaUrl, this.responseText);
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
            blobUrls.set(obj, url);
            obj.text().then((txt) => reportManifest(url, location.href, txt)).catch(() => {});
          }
        }
      } catch {}
      return url;
    };
  }

  document.addEventListener('encrypted', () => emit({ kind: 'eme' }), true);
  if (navigator.requestMediaKeySystemAccess) {
    const origReq = navigator.requestMediaKeySystemAccess.bind(navigator);
    navigator.requestMediaKeySystemAccess = function (...args) {
      emit({ kind: 'eme' });
      return origReq(...args);
    };
  }
})();
