'use strict';

importScripts('privacy.js', 'filters.js', 'tab_items.js', 'subtitles.js', 'request_id.js', 'tab_state.js');

const HOST = 'com.vela.bridge';
const NON_SECRET_HDR_RE = /^(referer|origin|user-agent)$/i;
const FULL_MEDIA_HDR_RE = /^(referer|origin|authorization|cookie|user-agent|x-)/i;
const MAX_ENQUEUE_BYTES = 960 * 1024;
const PENDING_XHR_TTL_MS = 4000;
const PENDING_XHR_MAX = 24;
const DEFINITELY_NON_MEDIA_MIMES = new Set([
  'application/json',
  'text/html',
  'text/css',
  'application/javascript',
  'text/javascript',
  'application/wasm',
  'application/pdf'
]);
// Strictly in-memory ephemeral store (never stored in st.recentHeaders or chrome.storage.session)
const pendingXhrByReq = new Map();
const pendingXhrByTabUrl = new Map();

function prunePendingXhr(now = Date.now()) {
  for (const [k, v] of pendingXhrByReq.entries()) {
    if (v.expiresAt <= now) pendingXhrByReq.delete(k);
  }
  for (const [k, v] of pendingXhrByTabUrl.entries()) {
    if (v.expiresAt <= now) pendingXhrByTabUrl.delete(k);
  }
  while (pendingXhrByReq.size > PENDING_XHR_MAX) {
    pendingXhrByReq.delete(pendingXhrByReq.keys().next().value);
  }
  while (pendingXhrByTabUrl.size > PENDING_XHR_MAX) {
    pendingXhrByTabUrl.delete(pendingXhrByTabUrl.keys().next().value);
  }
}

function rememberPendingXhr(d, headers) {
  if (!headers || headers.length === 0) return;
  const now = Date.now();
  prunePendingXhr(now);
  const entry = { tabId: d.tabId, url: d.url, headers, expiresAt: now + PENDING_XHR_TTL_MS };
  if (d.requestId != null) pendingXhrByReq.set(String(d.requestId), entry);
  pendingXhrByTabUrl.set(`${d.tabId}:${d.url}`, entry);
}

function takePendingXhr(requestId, tabId, url) {
  prunePendingXhr();
  let found = null;
  if (requestId != null) {
    const key = String(requestId);
    found = pendingXhrByReq.get(key) || null;
    pendingXhrByReq.delete(key);
  }
  const urlKey = `${tabId}:${url}`;
  if (!found) found = pendingXhrByTabUrl.get(urlKey) || null;
  pendingXhrByTabUrl.delete(urlKey);
  return found ? found.headers : [];
}

function purgePendingXhrForTab(tabId) {
  for (const [k, v] of pendingXhrByReq.entries()) {
    if (v.tabId === tabId) pendingXhrByReq.delete(k);
  }
  const prefix = `${tabId}:`;
  for (const k of pendingXhrByTabUrl.keys()) {
    if (k.startsWith(prefix)) pendingXhrByTabUrl.delete(k);
  }
}

function isDefinitelyNonMediaMime(ct) {
  return Boolean(ct) && (DEFINITELY_NON_MEDIA_MIMES.has(ct) || ct.startsWith('font/'));
}

function buildBoundedEnqueueMessage(rawMsg) {
  const msg = {
    ...rawMsg,
    headers: Array.isArray(rawMsg.headers) ? rawMsg.headers.slice() : [],
    subtitles: Array.isArray(rawMsg.subtitles) ? rawMsg.subtitles.map((s) => ({ ...s })) : []
  };
  const byteLen = () => UTF8_ENCODER.encode(JSON.stringify(msg)).length;
  if (byteLen() <= MAX_ENQUEUE_BYTES) return msg;
  for (const sub of msg.subtitles) {
    if (sub.headers && sub.headers.length > 0) sub.headers = [];
  }
  while (msg.subtitles.length > 0 && byteLen() > MAX_ENQUEUE_BYTES) {
    msg.subtitles.pop();
  }
  if (byteLen() > MAX_ENQUEUE_BYTES && msg.headers.length > 0) {
    msg.headers = msg.headers.filter((pair) => pair?.[0] && NON_SECRET_HDR_RE.test(String(pair[0])));
  }
  return msg;
}

const frameOf = (d) => velaFrameId(d.frameId);
const docOf = (d) => d.documentId || null;

chrome.webRequest.onBeforeRequest.addListener((d) => {
  if (d.tabId < 0 || (d.frameId ?? 0) !== 0) return;
  purgePendingXhrForTab(d.tabId);
  withTab(d.tabId, () => clearTab(d.tabId, d.url || '', ''));
}, { urls: ['http://*/*', 'https://*/*'], types: ['main_frame'] });

chrome.webRequest.onBeforeRequest.addListener((d) => {
  if (d.tabId < 0 || (d.frameId ?? 0) <= 0) return;
  withTab(d.tabId, () => clearFrameCandidates(d.tabId, d.frameId, null));
}, { urls: ['http://*/*', 'https://*/*'], types: ['sub_frame'] });

chrome.webRequest.onBeforeSendHeaders.addListener((d) => {
  if (d.tabId < 0 || velaIsSensitiveUrl(d.url) || (d.initiator && velaIsSensitiveUrl(d.initiator))) return;
  const isSub = velaIsSubtitleUrl(d.url) && !velaIsHlsSubtitleSegmentUrl(d.url);
  if (!isSub && velaIsNoiseUrl(d.url)) return;
  const isMedia = VELA_MEDIA_EXT_RE.test(d.url) || d.type === 'media';
  if (!isSub && !isMedia && d.type !== 'xmlhttprequest') return;
  const rawHeaders = d.requestHeaders || [];
  const knownPageUrl = tabs.get(d.tabId)?.pageUrl;
  const knownSensitive = Boolean(knownPageUrl && velaIsSensitiveUrl(knownPageUrl));
  if (!isSub && !isMedia && !knownSensitive && !tabs.get(d.tabId)?.items.has(d.url)) {
    const fullHdrs = rawHeaders
      .filter((h) => h.name && h.value && FULL_MEDIA_HDR_RE.test(h.name))
      .map((h) => [h.name, h.value]);
    if (fullHdrs.length > 0) rememberPendingXhr(d, fullHdrs);
  }
  withTab(d.tabId, async () => {
    const st = ensureTab(d.tabId);
    if (st.pageUrl && velaIsSensitiveUrl(st.pageUrl)) {
      takePendingXhr(d.requestId, d.tabId, d.url);
      return;
    }
    if (isSub) {
      const headers = rawHeaders
        .filter((h) => h.name && h.value && FULL_MEDIA_HDR_RE.test(h.name))
        .map((h) => [h.name, h.value]);
      if (headers.length > 0) velaRememberHeaders(st, d.url, headers);
      return;
    }
    const isKnownItem = st.items.has(d.url);
    if (isMedia || isKnownItem) {
      const headers = rawHeaders
        .filter((h) => h.name && h.value && FULL_MEDIA_HDR_RE.test(h.name))
        .map((h) => [h.name, h.value]);
      if (headers.length > 0) velaRememberHeaders(st, d.url, headers);
      const changed = recordCandidate(d.tabId, {
        url: d.url,
        page_url: isMedia ? (st.pageUrl || d.initiator || null) : undefined,
        headers,
        frame_id: frameOf(d),
        document_id: docOf(d),
        is_request: true
      });
      if (changed) await persistTab(d.tabId);
    } else {
      const nonSecret = rawHeaders
        .filter((h) => h.name && h.value && NON_SECRET_HDR_RE.test(h.name))
        .map((h) => [h.name, h.value]);
      if (nonSecret.length > 0) velaRememberHeaders(st, d.url, nonSecret);
    }
  });
}, { urls: ['http://*/*', 'https://*/*'] }, ['requestHeaders', 'extraHeaders']);

if (chrome.webRequest.onErrorOccurred) {
  chrome.webRequest.onErrorOccurred.addListener((d) => {
    if (d.tabId < 0) return;
    takePendingXhr(d.requestId, d.tabId, d.url);
  }, { urls: ['http://*/*', 'https://*/*'] });
}

chrome.webRequest.onHeadersReceived.addListener((d) => {
  if (d.tabId < 0 || velaIsSensitiveUrl(d.url) || (d.initiator && velaIsSensitiveUrl(d.initiator))) {
    takePendingXhr(d.requestId, d.tabId, d.url);
    return;
  }
  const ctHdr = (d.responseHeaders || []).find((h) => h.name && h.name.toLowerCase() === 'content-type');
  const ct = velaNormalizeMime(ctHdr?.value);
  const isSubUrl = velaIsSubtitleUrl(d.url);
  if (isSubUrl || velaIsSubtitleMime(ct)) {
    const promoted = takePendingXhr(d.requestId, d.tabId, d.url);
    const okStatus = typeof d.statusCode !== 'number' || (d.statusCode >= 200 && d.statusCode < 300);
    const allowedMime = !ct || velaIsSubtitleMime(ct) || ct === 'text/plain' || ct === 'application/octet-stream' || ct === 'application/xml' || ct === 'text/xml';
    if (okStatus && allowedMime && !velaIsHlsSubtitleSegmentUrl(d.url)) {
      withTab(d.tabId, async () => {
        if (recordSubtitle(d.tabId, {
          url: d.url,
          mime_type: ct || null,
          headers: promoted,
          source: 'network',
          frame_id: frameOf(d),
          document_id: docOf(d)
        })) await persistTab(d.tabId);
      });
    }
    return;
  }
  if (velaIsNoiseUrl(d.url)) {
    takePendingXhr(d.requestId, d.tabId, d.url);
    return;
  }
  if (velaIsNoiseMime(ct)) {
    const promoted = takePendingXhr(d.requestId, d.tabId, d.url);
    if (d.type === 'media' || tabs.get(d.tabId)?.items.has(d.url)) {
      withTab(d.tabId, async () => {
        if (recordCandidate(d.tabId, {
          url: d.url,
          mime_type: ct,
          headers: promoted,
          frame_id: frameOf(d),
          document_id: docOf(d)
        })) await persistTab(d.tabId);
      });
    }
    return;
  }
  if (VELA_MEDIA_EXT_RE.test(d.url) || ct.includes('mpegurl') || ct.includes('dash+xml') || ct.startsWith('video/') || ct.startsWith('audio/')) {
    const promoted = takePendingXhr(d.requestId, d.tabId, d.url);
    withTab(d.tabId, async () => {
      if (recordCandidate(d.tabId, {
        url: d.url,
        mime_type: ct || null,
        headers: promoted,
        frame_id: frameOf(d),
        document_id: docOf(d)
      })) await persistTab(d.tabId);
    });
    return;
  }
  if (isDefinitelyNonMediaMime(ct)) {
    takePendingXhr(d.requestId, d.tabId, d.url);
  }
}, { urls: ['http://*/*', 'https://*/*'] }, ['responseHeaders']);

chrome.tabs.onUpdated.addListener((tabId, info, tab) => {
  const nextUrl = info.url || tab?.url || '';
  const nextTitle = info.title || tab?.title || '';
  withTab(tabId, async () => {
    const st = ensureTab(tabId);
    if (info.url && st.pageUrl && navKey(info.url) !== navKey(st.pageUrl)) {
      await clearTab(tabId, info.url, nextTitle);
      return;
    }
    let dirty = false;
    if (!st.pageUrl && nextUrl) {
      st.pageUrl = nextUrl;
      dirty = true;
    }
    if (nextTitle && nextTitle !== st.title) {
      st.title = nextTitle;
      dirty = true;
    }
    if (dirty) await persistTab(tabId);
  });
});

chrome.tabs.onRemoved.addListener((tabId) => {
  purgePendingXhrForTab(tabId);
  withTab(tabId, async () => {
    tabs.delete(tabId);
    await chrome.storage.session.remove(tabKey(tabId));
  });
});

function isValidPageSignalUrl(rawUrl, rawBaseUrl, framePageUrl) {
  if (typeof rawUrl !== 'string' || !rawUrl.trim()) return false;
  let parsed;
  try { parsed = new URL(rawUrl.trim()); } catch { return false; }

  let frameOrigin = null;
  if (framePageUrl) {
    try {
      const fu = new URL(framePageUrl);
      if (fu.protocol === 'http:' || fu.protocol === 'https:') frameOrigin = fu.origin;
    } catch {}
  }

  if (parsed.protocol === 'blob:') {
    let inner;
    try { inner = new URL(parsed.pathname); } catch { return false; }
    if ((inner.protocol !== 'http:' && inner.protocol !== 'https:') || velaIsPrivateHost(inner.hostname)) return false;
    if (frameOrigin && inner.origin !== frameOrigin) return false;
    if (rawBaseUrl) {
      let bu;
      try { bu = new URL(String(rawBaseUrl).trim()); } catch { return false; }
      if ((bu.protocol !== 'http:' && bu.protocol !== 'https:') || velaIsPrivateHost(bu.hostname)) return false;
      if (frameOrigin && bu.origin !== frameOrigin) return false;
    }
    return true;
  }

  if ((parsed.protocol !== 'http:' && parsed.protocol !== 'https:') || velaIsPrivateHost(parsed.hostname)) return false;
  if (rawBaseUrl) {
    let bu;
    try { bu = new URL(String(rawBaseUrl).trim()); } catch { return false; }
    if ((bu.protocol !== 'http:' && bu.protocol !== 'https:') || velaIsPrivateHost(bu.hostname)) return false;
    if (bu.origin !== parsed.origin) return false;
  }
  return true;
}

function sendNative(msg) {
  return new Promise((resolve) => {
    chrome.runtime.sendNativeMessage(HOST, msg, (resp) => {
      resolve(chrome.runtime.lastError ? { op: 'error', code: 'host_unavailable', message: chrome.runtime.lastError.message } : resp);
    });
  });
}

// Replay any unconfirmed enqueue requests saved before a service worker restart, preserving request_id.
ready.then(() => velaReplayPendingEnqueues(sendNative, chrome.storage.session)).catch(() => {});

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (!msg || typeof msg !== 'object') return;
  if (msg.type === 'vela_request_page_hook' && sender.tab?.id >= 0) {
    if (velaIsSensitiveUrl(msg.pageUrl) || (sender.tab.url && velaIsSensitiveUrl(sender.tab.url))) return;
    chrome.scripting.executeScript({
      target: { tabId: sender.tab.id, frameIds: [sender.frameId || 0] },
      files: ['page-hook.js'], world: 'MAIN', injectImmediately: true
    }).catch(() => {});
    return;
  }

  if (msg.type === 'vela_page_signal' && sender.tab?.id >= 0) {
    const isTopFrame = (sender.frameId ?? 0) === 0;
    const topUrl = sender.tab.url || (isTopFrame ? msg.pageUrl : '') || '';
    const topTitle = sender.tab.title || (isTopFrame ? msg.title : '') || '';
    if (velaIsSensitiveUrl(msg.pageUrl) || (topUrl && velaIsSensitiveUrl(topUrl))) return;
    const tabId = sender.tab.id;
    withTab(tabId, async () => {
      const st = ensureTab(tabId);
      if (isTopFrame && st.pageUrl && topUrl && navKey(topUrl) !== navKey(st.pageUrl)) {
        await clearTab(tabId, topUrl, topTitle);
      }
      const cur = ensureTab(tabId);
      if (isTopFrame) {
        if (topUrl) cur.pageUrl = topUrl;
        if (topTitle) cur.title = topTitle;
      } else {
        if (!cur.pageUrl && topUrl) cur.pageUrl = topUrl;
        if (!cur.title && topTitle) cur.title = topTitle;
      }
      if (msg.payload?.kind === 'eme') {
        const newlyDetected = !cur.eme;
        cur.eme = true;
        for (const item of cur.items.values()) item.eme_encrypted = true;
        if (newlyDetected) cur.version += 1;
        updateBadge(tabId);
        await persistTab(tabId);
        if (newlyDetected) notifyTabUpdated(tabId);
      } else if (msg.payload?.kind === 'manifest') {
        if (!isValidPageSignalUrl(msg.payload.url, msg.payload.baseUrl || null, msg.pageUrl || topUrl || '')) return;
        const body = typeof msg.payload.body === 'string' ? msg.payload.body : null;
        if (body && UTF8_ENCODER.encode(body).length > 192 * 1024) return;
        const promotedHdrs = takePendingXhr(null, tabId, msg.payload.url);
        const fallbackHdrs = promotedHdrs.length > 0 ? promotedHdrs : (msg.payload.baseUrl ? takePendingXhr(null, tabId, msg.payload.baseUrl) : []);
        const added = recordCandidate(tabId, {
          url: msg.payload.url,
          base_url: msg.payload.baseUrl || msg.pageUrl || null,
          page_url: topUrl || cur.pageUrl || null,
          title: topTitle || cur.title || msg.title || null,
          headers: fallbackHdrs,
          manifest_body: body,
          eme_encrypted: cur.eme,
          frame_id: velaFrameId(sender.frameId ?? 0),
          document_id: sender.documentId || null
        });
        if (added) await persistTab(tabId);
      } else if (msg.payload?.kind === 'subtitle') {
        if (!isValidPageSignalUrl(msg.payload.url, null, msg.pageUrl || topUrl || '')) return;
        const promotedHdrs = takePendingXhr(null, tabId, msg.payload.url);
        const added = recordSubtitle(tabId, {
          url: msg.payload.url,
          lang: msg.payload.lang || null,
          label: msg.payload.label || null,
          format: msg.payload.format || null,
          headers: promotedHdrs,
          source: msg.payload.source || 'network',
          frame_id: velaFrameId(sender.frameId ?? 0),
          document_id: sender.documentId || null
        });
        if (added) await persistTab(tabId);
      } else if (msg.payload?.kind === 'subtitle_reject') {
        if (rejectSubtitle(tabId, msg.payload.url)) await persistTab(tabId);
      }
    });
    return;
  }

  if (msg.type === 'vela_frame_unloaded' && sender.tab?.id >= 0 && (sender.frameId ?? 0) > 0) {
    const tabId = sender.tab.id;
    withTab(tabId, () => clearFrameCandidates(tabId, sender.frameId, sender.documentId || null));
    return;
  }

  if (msg.type === 'popup_clear_tab' && !sender?.tab && typeof msg.tabId === 'number') {
    purgePendingXhrForTab(msg.tabId);
    (async () => {
      await withTab(msg.tabId, () => clearTabItems(msg.tabId));
      sendResponse({ ok: true, tabId: msg.tabId, itemCount: tabs.get(msg.tabId)?.items.size ?? 0 });
    })();
    return true;
  }

  if (msg.type === 'popup_get_state' && !sender?.tab) {
    (async () => {
      const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
      const pageUrl = tab?.url || '';
      const sensitive = velaIsSensitiveUrl(pageUrl);
      let st = null;
      let capturedVersion = 0;
      if (tab) {
        await withTab(tab.id, async () => {
          const cur = ensureTab(tab.id);
          if (cur.pageUrl && pageUrl && navKey(pageUrl) !== navKey(cur.pageUrl)) {
            await clearTab(tab.id, pageUrl, tab.title || '');
          } else if (!cur.pageUrl && pageUrl) {
            cur.pageUrl = pageUrl;
            if (tab.title) cur.title = tab.title;
            await persistTab(tab.id);
          }
          st = tabs.get(tab.id) || null;
          capturedVersion = st?.version ?? 0;
        });
      }
      const ping = await sendNative({ op: 'ping' });
      let candidates = [];
      if (sensitive && tab) {
        await withTab(tab.id, async () => {
          const cur = tabs.get(tab.id);
          if (cur) {
            cur.badgeCount = 0;
            updateBadge(tab.id);
            await persistTab(tab.id);
          }
        });
      } else if (!sensitive && ping.op === 'pong' && tab && st) {
        if (st.items.size > 0) {
          const res = await sendNative({ op: 'analyze_candidates', candidates: buildBoundedCandidates(st.items) });
          if (res.op === 'analyzed') {
            candidates = res.candidates || [];
            await withTab(tab.id, async () => {
              const cur = tabs.get(tab.id);
              if (cur && cur.version === capturedVersion) {
                cur.badgeCount = candidates.length;
                updateBadge(tab.id);
                await persistTab(tab.id);
              }
            });
          }
        } else {
          await withTab(tab.id, async () => {
            const cur = tabs.get(tab.id);
            if (cur && cur.version === capturedVersion) {
              cur.badgeCount = 0;
              updateBadge(tab.id);
              await persistTab(tab.id);
            }
          });
        }
      }
      sendResponse({
        tabId: tab?.id ?? null,
        extensionId: chrome.runtime.id, hostConnected: ping.op === 'pong',
        hostError: ping.op === 'error' ? ping.message : null,
        pageUrl, pageTitle: tab?.title || '', sensitive, emeDetected: Boolean(st?.eme), candidates
      });
    })();
    return true;
  }

  if (msg.type === 'popup_enqueue' && !sender?.tab) {
    (async () => {
      let raw = null;
      let subtitles = [];
      if (typeof msg.tabId === 'number') {
        await withTab(msg.tabId, async () => {
          const cur = tabs.get(msg.tabId) || null;
          raw = cur?.items.get(msg.url) || null;
          subtitles = velaSelectSubtitlesForCandidate(cur, raw);
        });
      }
      const manifestBody = msg.hasInlineManifest === false ? null : (raw?.manifest_body || null);
      const requestId = typeof msg.requestId === 'string' && msg.requestId.trim()
        ? msg.requestId.trim()
        : velaGenerateRequestId();
      const bounded = buildBoundedEnqueueMessage({
        op: 'enqueue_media', source_url: msg.url, base_url: raw?.base_url || msg.baseUrl || null,
        page_url: msg.pageUrl || null, title: msg.title || null, headers: raw?.headers || [],
        manifest_body: manifestBody,
        eme_encrypted: Boolean(raw?.eme_encrypted || msg.emeDetected), action: msg.action || 'preview',
        subtitles,
        request_id: requestId
      });
      sendResponse(await velaSendEnqueueWithIdempotency(bounded, sendNative, chrome.storage.session));
    })();
    return true;
  }
});
