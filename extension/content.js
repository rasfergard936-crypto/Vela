'use strict';

(() => {
  const isHttp = (raw) => {
    try {
      const p = new URL(String(raw || '')).protocol;
      return p === 'http:' || p === 'https:';
    } catch {
      return false;
    }
  };

  const resolveEffectivePageUrl = () => {
    const href = String(location.href || '');
    if (isHttp(href)) return href;
    if (href === 'about:blank' || href === 'about:srcdoc') {
      if (typeof document !== 'undefined' && isHttp(document.referrer)) return document.referrer;
      const anc = location.ancestorOrigins && location.ancestorOrigins[0];
      if (isHttp(anc)) return anc;
    }
    return '';
  };

  const effectiveUrl = resolveEffectivePageUrl();
  if (!effectiveUrl || typeof velaIsSensitiveUrl !== 'function' || velaIsSensitiveUrl(effectiveUrl)) return;

  if (window !== window.top) {
    window.addEventListener('pagehide', () => {
      try { chrome.runtime.sendMessage({ type: 'vela_frame_unloaded' }).catch(() => {}); } catch {}
    });
  }

  chrome.runtime.sendMessage({ type: 'vela_request_page_hook', pageUrl: effectiveUrl }).catch(() => {});

  window.addEventListener('message', (event) => {
    if (event.source !== window || !event.data || event.data.__velaPageHook !== true) return;
    chrome.runtime.sendMessage({
      type: 'vela_page_signal',
      pageUrl: effectiveUrl,
      title: document.title || '',
      payload: event.data.payload
    }).catch(() => {});
  });
})();
