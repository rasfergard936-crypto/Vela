'use strict';

importScripts('privacy.js', 'filters.js', 'tab_items.js', 'subtitles.js', 'tab_state.js');

const HOST = 'com.vela.bridge';
const NON_SECRET_HDR_RE = /^(referer|origin|user-agent)$/i;
const FULL_MEDIA_HDR_RE = /^(referer|origin|authorization|cookie|user-agent|x-)/i;
const frameOf = (d) => velaFrameId(d.frameId);
const docOf = (d) => d.documentId || null;

chrome.webRequest.onBeforeRequest.addListener((d) => {
  if (d.tabId < 0 || (d.frameId ?? 0) !== 0) return;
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
  withTab(d.tabId, async () => {
    const st = ensureTab(d.tabId);
    if (st.pageUrl && velaIsSensitiveUrl(st.pageUrl)) return;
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

chrome.webRequest.onHeadersReceived.addListener((d) => {
  if (d.tabId < 0 || velaIsSensitiveUrl(d.url) || (d.initiator && velaIsSensitiveUrl(d.initiator))) return;
  const ctHdr = (d.responseHeaders || []).find((h) => h.name && h.name.toLowerCase() === 'content-type');
  const ct = velaNormalizeMime(ctHdr?.value);
  const isSubUrl = velaIsSubtitleUrl(d.url);
  if (isSubUrl || velaIsSubtitleMime(ct)) {
    const okStatus = typeof d.statusCode !== 'number' || (d.statusCode >= 200 && d.statusCode < 300);
    const allowedMime = !ct || velaIsSubtitleMime(ct) || ct === 'text/plain' || ct === 'application/octet-stream' || ct === 'application/xml' || ct === 'text/xml';
    if (okStatus && allowedMime && !velaIsHlsSubtitleSegmentUrl(d.url)) {
      withTab(d.tabId, async () => {
        if (recordSubtitle(d.tabId, {
          url: d.url,
          mime_type: ct || null,
          source: 'network',
          frame_id: frameOf(d),
          document_id: docOf(d)
        })) await persistTab(d.tabId);
      });
    }
    return;
  }
  if (velaIsNoiseUrl(d.url)) return;
  if (velaIsNoiseMime(ct)) {
    if (d.type === 'media' || tabs.get(d.tabId)?.items.has(d.url)) {
      withTab(d.tabId, async () => {
        if (recordCandidate(d.tabId, {
          url: d.url,
          mime_type: ct,
          frame_id: frameOf(d),
          document_id: docOf(d)
        })) await persistTab(d.tabId);
      });
    }
    return;
  }
  if (VELA_MEDIA_EXT_RE.test(d.url) || ct.includes('mpegurl') || ct.includes('dash+xml') || ct.startsWith('video/') || ct.startsWith('audio/')) {
    withTab(d.tabId, async () => {
      if (recordCandidate(d.tabId, {
        url: d.url,
        mime_type: ct || null,
        frame_id: frameOf(d),
        document_id: docOf(d)
      })) await persistTab(d.tabId);
    });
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
  withTab(tabId, async () => {
    tabs.delete(tabId);
    await chrome.storage.session.remove(tabKey(tabId));
  });
});

function sendNative(msg) {
  return new Promise((resolve) => {
    chrome.runtime.sendNativeMessage(HOST, msg, (resp) => {
      resolve(chrome.runtime.lastError ? { op: 'error', code: 'host_unavailable', message: chrome.runtime.lastError.message } : resp);
    });
  });
}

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
        const body = typeof msg.payload.body === 'string' ? msg.payload.body : null;
        if (body && UTF8_ENCODER.encode(body).length > 192 * 1024) return;
        const added = recordCandidate(tabId, {
          url: msg.payload.url,
          base_url: msg.payload.baseUrl || msg.pageUrl || null,
          page_url: topUrl || cur.pageUrl || null,
          title: topTitle || cur.title || msg.title || null,
          manifest_body: body,
          eme_encrypted: cur.eme,
          frame_id: velaFrameId(sender.frameId ?? 0),
          document_id: sender.documentId || null
        });
        if (added) await persistTab(tabId);
      } else if (msg.payload?.kind === 'subtitle') {
        const added = recordSubtitle(tabId, {
          url: msg.payload.url,
          lang: msg.payload.lang || null,
          label: msg.payload.label || null,
          format: msg.payload.format || null,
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
      sendResponse(await sendNative({
        op: 'enqueue_media', source_url: msg.url, base_url: raw?.base_url || msg.baseUrl || null,
        page_url: msg.pageUrl || null, title: msg.title || null, headers: raw?.headers || [],
        manifest_body: manifestBody,
        eme_encrypted: Boolean(raw?.eme_encrypted || msg.emeDetected), action: msg.action || 'preview',
        subtitles
      }));
    })();
    return true;
  }
});
