'use strict';

(() => {
  if (typeof velaIsSensitiveUrl !== 'function' || velaIsSensitiveUrl(location.href)) return;

  if (window !== window.top) {
    window.addEventListener('pagehide', () => {
      try { chrome.runtime.sendMessage({ type: 'vela_frame_unloaded' }).catch(() => {}); } catch {}
    });
  }

  chrome.runtime.sendMessage({ type: 'vela_request_page_hook', pageUrl: location.href }).catch(() => {});

  window.addEventListener('message', (event) => {
    if (event.source !== window || !event.data || event.data.__velaPageHook !== true) return;
    chrome.runtime.sendMessage({
      type: 'vela_page_signal',
      pageUrl: location.href,
      title: document.title || '',
      payload: event.data.payload
    }).catch(() => {});
  });
})();
