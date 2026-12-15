'use strict';

importScripts('privacy.js');

const HOST = 'com.vela.bridge';
const MEDIA_EXT_RE = /\.(m3u8|mpd|mp4|webm|mkv|m4a|mp3)(?:$|[?#])/i;
const SAFE_HDR_RE = /^(referer|origin|authorization|cookie|user-agent|x-)/i;
const MAX_ANALYZE_BYTES = 800 * 1024;
const tabs = new Map();

function ensureTab(tabId) {
  if (!tabs.has(tabId)) {
    tabs.set(tabId, { pageUrl: '', title: '', eme: false, items: new Map(), recentHeaders: new Map() });
  }
  return tabs.get(tabId);
}

function updateBadge(tabId) {
  const st = tabs.get(tabId);
  if (!st) return;
  const count = st.items.size;
  chrome.action.setBadgeText({ tabId, text: st.eme && count === 0 ? 'DRM' : count > 0 ? String(count) : '' }).catch(() => {});
  chrome.action.setBadgeBackgroundColor({ tabId, color: st.eme ? '#F43F5E' : '#5B7CFA' }).catch(() => {});
}

function rememberHeaders(st, url, headers) {
  if (!url || !headers || headers.length === 0) return;
  const merged = new Map(st.recentHeaders.get(url) || []);
  for (const [k, v] of headers) merged.set(k, v);
  st.recentHeaders.set(url, Array.from(merged.entries()));
  if (st.recentHeaders.size > 50) st.recentHeaders.delete(st.recentHeaders.keys().next().value);
}

function recordCandidate(tabId, entry) {
  const st = ensureTab(tabId);
  if (!entry.url || velaIsSensitiveUrl(entry.url) || (st.pageUrl && velaIsSensitiveUrl(st.pageUrl))) return;
  const prev = st.items.get(entry.url) || { url: entry.url, headers: [], eme_encrypted: st.eme };
  const hdrMap = new Map(prev.headers);
  for (const [k, v] of st.recentHeaders.get(entry.base_url || entry.url) || []) hdrMap.set(k, v);
  for (const [k, v] of entry.headers || []) hdrMap.set(k, v);
  st.items.set(entry.url, {
    url: entry.url,
    base_url: entry.base_url || prev.base_url || null,
    page_url: entry.page_url || st.pageUrl || null,
    title: entry.title || st.title || prev.title || null,
    mime_type: entry.mime_type || prev.mime_type || null,
    headers: Array.from(hdrMap.entries()),
    manifest_body: entry.manifest_body || prev.manifest_body || null,
    eme_encrypted: Boolean(prev.eme_encrypted || entry.eme_encrypted || st.eme)
  });
  if (st.items.size > 40) st.items.delete(st.items.keys().next().value);
  updateBadge(tabId);
}

chrome.webRequest.onBeforeSendHeaders.addListener((d) => {
  if (d.tabId < 0 || velaIsSensitiveUrl(d.url) || (d.initiator && velaIsSensitiveUrl(d.initiator))) return;
  const isMedia = MEDIA_EXT_RE.test(d.url) || d.type === 'media';
  if (!isMedia && d.type !== 'xmlhttprequest') return;
  const headers = (d.requestHeaders || [])
    .filter((h) => h.name && h.value && SAFE_HDR_RE.test(h.name))
    .map((h) => [h.name, h.value]);
  if (d.type === 'xmlhttprequest') rememberHeaders(ensureTab(d.tabId), d.url, headers);
  if (isMedia) {
    recordCandidate(d.tabId, { url: d.url, page_url: d.initiator || null, headers });
  } else if (tabs.get(d.tabId)?.items.has(d.url)) {
    recordCandidate(d.tabId, { url: d.url, headers });
  }
}, { urls: ['http://*/*', 'https://*/*'] }, ['requestHeaders', 'extraHeaders']);

chrome.webRequest.onHeadersReceived.addListener((d) => {
  if (d.tabId < 0 || velaIsSensitiveUrl(d.url)) return;
  const ctHdr = (d.responseHeaders || []).find((h) => h.name && h.name.toLowerCase() === 'content-type');
  const ct = ctHdr?.value?.toLowerCase() || '';
  if (MEDIA_EXT_RE.test(d.url) || ct.includes('mpegurl') || ct.includes('dash+xml') || ct.startsWith('video/') || ct.startsWith('audio/')) {
    recordCandidate(d.tabId, { url: d.url, mime_type: ct || null });
  }
}, { urls: ['http://*/*', 'https://*/*'] }, ['responseHeaders']);

chrome.tabs.onUpdated.addListener((tabId, info) => {
  if (info.status === 'loading' && info.url) {
    tabs.delete(tabId);
    ensureTab(tabId).pageUrl = info.url;
    updateBadge(tabId);
  }
  if (info.title && tabs.has(tabId)) tabs.get(tabId).title = info.title;
});
chrome.tabs.onRemoved.addListener((tabId) => tabs.delete(tabId));

function sendNative(msg) {
  return new Promise((resolve) => {
    chrome.runtime.sendNativeMessage(HOST, msg, (resp) => {
      resolve(chrome.runtime.lastError ? { op: 'error', code: 'host_unavailable', message: chrome.runtime.lastError.message } : resp);
    });
  });
}

function buildBoundedCandidates(items) {
  const out = [];
  let bytes = 64;
  for (const item of items.values()) {
    const size = JSON.stringify(item).length;
    if (bytes + size > MAX_ANALYZE_BYTES) continue;
    bytes += size + 1;
    out.push(item);
  }
  return out;
}

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (msg.type === 'vela_request_page_hook' && sender.tab?.id >= 0) {
    if (velaIsSensitiveUrl(sender.tab.url || msg.pageUrl)) return;
    chrome.scripting.executeScript({
      target: { tabId: sender.tab.id, frameIds: [sender.frameId || 0] },
      files: ['page-hook.js'],
      world: 'MAIN',
      injectImmediately: true
    }).catch(() => {});
    return;
  }

  if (msg.type === 'vela_page_signal' && sender.tab?.id >= 0) {
    if (velaIsSensitiveUrl(msg.pageUrl)) return;
    const st = ensureTab(sender.tab.id);
    st.pageUrl = msg.pageUrl;
    st.title = msg.title || st.title;
    if (msg.payload?.kind === 'eme') {
      st.eme = true;
      for (const item of st.items.values()) item.eme_encrypted = true;
      updateBadge(sender.tab.id);
    } else if (msg.payload?.kind === 'manifest') {
      recordCandidate(sender.tab.id, {
        url: msg.payload.url, base_url: msg.payload.baseUrl, page_url: msg.pageUrl,
        title: msg.title, manifest_body: msg.payload.body, eme_encrypted: st.eme
      });
    }
    return;
  }

  if (msg.type === 'popup_get_state') {
    (async () => {
      const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
      const pageUrl = tab?.url || '';
      const sensitive = velaIsSensitiveUrl(pageUrl);
      const ping = await sendNative({ op: 'ping' });
      const st = tab ? tabs.get(tab.id) : null;
      let candidates = [];
      if (!sensitive && ping.op === 'pong' && st && st.items.size > 0) {
        const res = await sendNative({ op: 'analyze_candidates', candidates: buildBoundedCandidates(st.items) });
        if (res.op === 'analyzed') candidates = res.candidates || [];
      }
      sendResponse({
        extensionId: chrome.runtime.id, hostConnected: ping.op === 'pong',
        hostError: ping.op === 'error' ? ping.message : null,
        pageUrl, pageTitle: tab?.title || '', sensitive, emeDetected: Boolean(st?.eme), candidates
      });
    })();
    return true;
  }

  if (msg.type === 'popup_enqueue') {
    (async () => {
      const st = tabs.get(msg.tabId);
      const raw = st?.items.get(msg.url);
      sendResponse(await sendNative({
        op: 'enqueue_media', source_url: msg.url, base_url: raw?.base_url || msg.baseUrl || null,
        page_url: msg.pageUrl || null, title: msg.title || null, headers: raw?.headers || [],
        manifest_body: raw?.manifest_body || null,
        eme_encrypted: Boolean(raw?.eme_encrypted || msg.emeDetected), action: msg.action || 'preview'
      }));
    })();
    return true;
  }
});
