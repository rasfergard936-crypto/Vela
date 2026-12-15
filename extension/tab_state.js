'use strict';

const MAX_ANALYZE_BYTES = 800 * 1024;
const TAB_PREFIX = 'tab_';
const tabs = new Map();
const tabLocks = new Map();

const tabKey = (tabId) => `${TAB_PREFIX}${tabId}`;
const navKey = (rawUrl) => String(rawUrl || '').split('#')[0];

function newTabState(pageUrl = '', title = '') {
  return { pageUrl, title, eme: false, badgeCount: null, version: 0, items: new Map(), recentHeaders: new Map() };
}

function serializeTab(st) {
  return {
    pageUrl: st.pageUrl,
    title: st.title,
    eme: st.eme,
    badgeCount: st.badgeCount,
    version: st.version,
    items: Array.from(st.items.entries()),
    recentHeaders: Array.from(st.recentHeaders.entries())
  };
}

function deserializeTab(raw) {
  return {
    pageUrl: raw?.pageUrl || '',
    title: raw?.title || '',
    eme: Boolean(raw?.eme),
    badgeCount: typeof raw?.badgeCount === 'number' ? raw.badgeCount : null,
    version: Number.isInteger(raw?.version) ? raw.version : 0,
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

function notifyTabUpdated(tabId) {
  try {
    chrome.runtime.sendMessage({ type: 'vela_tab_updated', tabId }).catch(() => {});
  } catch {}
}

function updateBadge(tabId) {
  const st = tabs.get(tabId);
  const count = st
    ? (typeof st.badgeCount === 'number' ? st.badgeCount : velaCountDisplayableItems(st.items))
    : 0;
  const eme = Boolean(st?.eme);
  chrome.action.setBadgeText({ tabId, text: eme && count === 0 ? 'DRM' : count > 0 ? String(count) : '' }).catch(() => {});
  chrome.action.setBadgeBackgroundColor({ tabId, color: eme ? '#F43F5E' : '#5B7CFA' }).catch(() => {});
}

async function clearTab(tabId, nextUrl = '', nextTitle = '') {
  tabs.set(tabId, newTabState(nextUrl, nextTitle));
  updateBadge(tabId);
  await persistTab(tabId);
  notifyTabUpdated(tabId);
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
  const existed = st.items.has(entry.url);
  const prev = st.items.get(entry.url) || { url: entry.url, headers: [], eme_encrypted: st.eme };
  const nextManifest = entry.manifest_body || prev.manifest_body || null;
  const nextMime = entry.mime_type || prev.mime_type || null;

  if (velaIsNoiseCandidate(entry.url, nextMime, Boolean(nextManifest))) {
    if (existed && !prev.manifest_body) {
      st.items.delete(entry.url);
      st.version += 1;
      st.badgeCount = null;
      updateBadge(tabId);
      notifyTabUpdated(tabId);
      return true;
    }
    return false;
  }

  let mergedHdrs = mergeHeaders(prev.headers, st.recentHeaders.get(entry.base_url || entry.url));
  mergedHdrs = mergeHeaders(mergedHdrs, entry.headers);
  st.items.set(entry.url, {
    url: entry.url,
    base_url: entry.base_url || prev.base_url || null,
    page_url: entry.page_url || st.pageUrl || null,
    title: entry.title || st.title || prev.title || null,
    mime_type: nextMime,
    headers: mergedHdrs,
    manifest_body: nextManifest,
    eme_encrypted: Boolean(prev.eme_encrypted || entry.eme_encrypted || st.eme)
  });
  velaEvictOldestCandidate(st.items, 40);

  const meaningful = !existed || (!prev.manifest_body && Boolean(entry.manifest_body)) || (!prev.mime_type && Boolean(entry.mime_type));
  if (meaningful) {
    st.version += 1;
    st.badgeCount = null;
  }
  updateBadge(tabId);
  if (meaningful) notifyTabUpdated(tabId);
  return true;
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
