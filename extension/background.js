'use strict';

importScripts('privacy.js');

const HOST = 'com.vela.bridge';
const MEDIA_EXT_RE = /\.(m3u8|mpd|mp4|webm|mkv|m4a|mp3)(?:$|[?#])/i;
const SAFE_HDR_RE = /^(referer|origin|authorization|cookie|user-agent|x-)/i;
const MAX_ANALYZE_BYTES = 800 * 1024;
const TAB_PREFIX = 'tab_';
const tabs = new Map();
const tabLocks = new Map();

const tabKey = (tabId) => `${TAB_PREFIX}${tabId}`;
const navKey = (rawUrl) => String(rawUrl || '').split('#')[0];

function newTabState(pageUrl = '', title = '') {
  return { pageUrl, title, eme: false, items: new Map(), recentHeaders: new Map() };
}

function serializeTab(st) {
  return {
    pageUrl: st.pageUrl,
    title: st.title,
    eme: st.eme,
    items: Array.from(st.items.entries()),
    recentHeaders: Array.from(st.recentHeaders.entries())
  };
}

function deserializeTab(raw) {
  return {
    pageUrl: raw?.pageUrl || '',
    title: raw?.title || '',
    eme: Boolean(raw?.eme),
    items: new Map(Array.isArray(raw?.items) ? raw.items : []),
    recentHeaders: new Map(Array.isArray(raw?.recentHeaders) ? raw.recentHeaders : [])
  };
}

async function hydrateFromSession() {
  try {
    const [stored, openTabs] = await Promise.all([
      chrome.storage.session.get(null),
      chrome.tabs.query({})
    ]);
    const openIds = new Set(openTabs.map((t) => t.id));
    const staleKeys = [];
    for (const [k, val] of Object.entries(stored || {})) {
      if (!k.startsWith(TAB_PREFIX)) continue;
      const tabId = Number(k.slice(TAB_PREFIX.length));
      if (!Number.isInteger(tabId) || !openIds.has(tabId)) {
        staleKeys.push(k);
        continue;
      }
      if (!tabs.has(tabId)) tabs.set(tabId, deserializeTab(val));
      updateBadge(tabId);
    }
    if (staleKeys.length > 0) {
      await chrome.storage.session.remove(staleKeys);
    }
  } catch {}
}

const ready = hydrateFromSession();

function withTab(tabId, fn) {
  const prev = tabLocks.get(tabId) || Promise.resolve();
  const next = prev.then(() => ready).then(() => fn()).catch(() => {});
  tabLocks.set(tabId, next);
  next.finally(() => {
    if (tabLocks.get(tabId) === next) tabLocks.delete(tabId);
  });
  return next;
}

async function persistTab(tabId) {
  const st = tabs.get(tabId);
  if (!st) return;
  try {
    await chrome.storage.session.set({ [tabKey(tabId)]: serializeTab(st) });
  } catch {
    for (const item of st.items.values()) {
      if (item.manifest_body) {
        item.manifest_body = null;
        break;
      }
    }
    try { await chrome.storage.session.set({ [tabKey(tabId)]: serializeTab(st) }); } catch {}
  }
}

function ensureTab(tabId) {
  if (!tabs.has(tabId)) tabs.set(tabId, newTabState());
  return tabs.get(tabId);
}

function updateBadge(tabId) {
  const st = tabs.get(tabId);
  const count = st ? st.items.size : 0;
  const eme = Boolean(st?.eme);
  chrome.action.setBadgeText({ tabId, text: eme && count === 0 ? 'DRM' : count > 0 ? String(count) : '' }).catch(() => {});
  chrome.action.setBadgeBackgroundColor({ tabId, color: eme ? '#F43F5E' : '#5B7CFA' }).catch(() => {});
}

async function clearTab(tabId, nextUrl = '', nextTitle = '') {
  tabs.set(tabId, newTabState(nextUrl, nextTitle));
  updateBadge(tabId);
  await persistTab(tabId);
}

function mergeHeaders(baseList, extraList) {
  const byLower = new Map();
  for (const pair of baseList || []) {
    if (pair?.[0] && pair?.[1]) byLower.set(String(pair[0]).toLowerCase(), [pair[0], pair[1]]);
  }
  for (const pair of extraList || []) {
    if (pair?.[0] && pair?.[1]) byLower.set(String(pair[0]).toLowerCase(), [pair[0], pair[1]]);
  }
  return Array.from(byLower.values());
}

function rememberHeaders(st, url, headers) {
  if (!url || !headers || headers.length === 0) return;
  st.recentHeaders.set(url, mergeHeaders(st.recentHeaders.get(url), headers));
  if (st.recentHeaders.size > 50) st.recentHeaders.delete(st.recentHeaders.keys().next().value);
}

function recordCandidate(tabId, entry) {
  const st = ensureTab(tabId);
  if (!entry.url || velaIsSensitiveUrl(entry.url) || (st.pageUrl && velaIsSensitiveUrl(st.pageUrl))) return false;
  const prev = st.items.get(entry.url) || { url: entry.url, headers: [], eme_encrypted: st.eme };
  let mergedHdrs = mergeHeaders(prev.headers, st.recentHeaders.get(entry.base_url || entry.url));
  mergedHdrs = mergeHeaders(mergedHdrs, entry.headers);
  st.items.set(entry.url, {
    url: entry.url,
    base_url: entry.base_url || prev.base_url || null,
    page_url: entry.page_url || st.pageUrl || null,
    title: entry.title || st.title || prev.title || null,
    mime_type: entry.mime_type || prev.mime_type || null,
    headers: mergedHdrs,
    manifest_body: entry.manifest_body || prev.manifest_body || null,
    eme_encrypted: Boolean(prev.eme_encrypted || entry.eme_encrypted || st.eme)
  });
  if (st.items.size > 40) st.items.delete(st.items.keys().next().value);
  updateBadge(tabId);
  return true;
}

chrome.webRequest.onBeforeRequest.addListener((d) => {
  if (d.tabId < 0 || (d.frameId ?? 0) !== 0) return;
  withTab(d.tabId, () => clearTab(d.tabId, d.url || '', ''));
}, { urls: ['http://*/*', 'https://*/*'], types: ['main_frame'] });

chrome.webRequest.onBeforeSendHeaders.addListener((d) => {
  if (d.tabId < 0 || velaIsSensitiveUrl(d.url) || (d.initiator && velaIsSensitiveUrl(d.initiator))) return;
  const isMedia = MEDIA_EXT_RE.test(d.url) || d.type === 'media';
  if (!isMedia && d.type !== 'xmlhttprequest') return;
  const headers = (d.requestHeaders || [])
    .filter((h) => h.name && h.value && SAFE_HDR_RE.test(h.name))
    .map((h) => [h.name, h.value]);
  withTab(d.tabId, async () => {
    const st = ensureTab(d.tabId);
    let dirty = false;
    if ((isMedia || d.type === 'xmlhttprequest') && headers.length > 0) {
      rememberHeaders(st, d.url, headers);
      dirty = true;
    }
    if (isMedia) {
      dirty = recordCandidate(d.tabId, { url: d.url, page_url: st.pageUrl || d.initiator || null, headers }) || dirty;
    } else if (st.items.has(d.url)) {
      dirty = recordCandidate(d.tabId, { url: d.url, headers }) || dirty;
    }
    if (dirty) await persistTab(d.tabId);
  });
}, { urls: ['http://*/*', 'https://*/*'] }, ['requestHeaders', 'extraHeaders']);

chrome.webRequest.onHeadersReceived.addListener((d) => {
  if (d.tabId < 0 || velaIsSensitiveUrl(d.url)) return;
  const ctHdr = (d.responseHeaders || []).find((h) => h.name && h.name.toLowerCase() === 'content-type');
  const ct = ctHdr?.value?.toLowerCase() || '';
  if (MEDIA_EXT_RE.test(d.url) || ct.includes('mpegurl') || ct.includes('dash+xml') || ct.startsWith('video/') || ct.startsWith('audio/')) {
    withTab(d.tabId, async () => {
      if (recordCandidate(d.tabId, { url: d.url, mime_type: ct || null })) await persistTab(d.tabId);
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
      if (isTopFrame) {
        if (st.pageUrl && topUrl && navKey(topUrl) !== navKey(st.pageUrl)) {
          await clearTab(tabId, topUrl, topTitle);
        }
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
        cur.eme = true;
        for (const item of cur.items.values()) item.eme_encrypted = true;
        updateBadge(tabId);
        await persistTab(tabId);
      } else if (msg.payload?.kind === 'manifest') {
        const added = recordCandidate(tabId, {
          url: msg.payload.url,
          base_url: msg.payload.baseUrl || msg.pageUrl || null,
          page_url: topUrl || cur.pageUrl || null,
          title: topTitle || cur.title || msg.title || null,
          manifest_body: msg.payload.body,
          eme_encrypted: cur.eme
        });
        if (added) await persistTab(tabId);
      }
    });
    return;
  }

  if (msg.type === 'popup_get_state') {
    (async () => {
      const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
      const pageUrl = tab?.url || '';
      const sensitive = velaIsSensitiveUrl(pageUrl);
      let st = null;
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
        });
      }
      const ping = await sendNative({ op: 'ping' });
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
      let raw = null;
      if (typeof msg.tabId === 'number') {
        await withTab(msg.tabId, async () => {
          raw = tabs.get(msg.tabId)?.items.get(msg.url) || null;
        });
      }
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
