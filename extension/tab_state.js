'use strict';

const MAX_ANALYZE_BYTES = 800 * 1024;
const ANALYZE_SAFE_HDR_RE = /^(referer|origin|user-agent)$/i;
const NAV_STRIP_PARAMS = [
  't', 'time', 'start', 'seek',
  'utm_source', 'utm_medium', 'utm_campaign', 'utm_term', 'utm_content',
  'fbclid', 'gclid', 'si', 'pp', 'feature'
];
const TAB_PREFIX = 'tab_';
const tabs = new Map();
const tabLocks = new Map();

const tabKey = (tabId) => `${TAB_PREFIX}${tabId}`;
const navKey = (rawUrl) => {
  const s = String(rawUrl || '');
  try {
    const u = new URL(s);
    u.hash = '';
    for (const key of NAV_STRIP_PARAMS) {
      u.searchParams.delete(key);
    }
    return u.toString();
  } catch {
    return s.split('#')[0];
  }
};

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
      if (!tabs.has(tabId)) tabs.set(tabId, velaDeserializeTab(val));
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
    await chrome.storage.session.set({ [tabKey(tabId)]: velaSerializeTab(st) });
  } catch {
    const victims = Array.from(st.items.values())
      .filter((item) => Boolean(item?.manifest_body))
      .sort((a, b) => {
        const aBlob = String(a?.url || '').toLowerCase().startsWith('blob:') ? 1 : 0;
        const bBlob = String(b?.url || '').toLowerCase().startsWith('blob:') ? 1 : 0;
        if (aBlob !== bBlob) return aBlob - bBlob;
        return (a.capture_seq || 0) - (b.capture_seq || 0);
      });
    for (const victim of victims) {
      victim.manifest_body = null;
      try {
        await chrome.storage.session.set({ [tabKey(tabId)]: velaSerializeTab(st) });
        return;
      } catch {}
    }
  }
}

function ensureTab(tabId) {
  if (!tabs.has(tabId)) tabs.set(tabId, velaNewTabState());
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
  tabs.set(tabId, velaNewTabState(nextUrl, nextTitle));
  updateBadge(tabId);
  await persistTab(tabId);
  notifyTabUpdated(tabId);
}

async function clearFrameCandidates(tabId, frameId, documentId) {
  const st = tabs.get(tabId);
  if (!st || !velaClearFrameItems(st, frameId, documentId)) return false;
  st.version += 1;
  st.badgeCount = null;
  updateBadge(tabId);
  await persistTab(tabId);
  notifyTabUpdated(tabId);
  return true;
}

async function clearTabItems(tabId) {
  const st = tabs.get(tabId);
  if (!st || !velaClearTabItems(st)) return false;
  st.version += 1;
  st.badgeCount = null;
  updateBadge(tabId);
  await persistTab(tabId);
  notifyTabUpdated(tabId);
  return true;
}

function recordCandidate(tabId, entry) {
  const st = ensureTab(tabId);
  const res = velaUpsertCandidate(st, entry);
  if (!res) return false;
  if (res.meaningful) {
    st.version += 1;
    st.badgeCount = null;
  }
  updateBadge(tabId);
  if (res.meaningful) notifyTabUpdated(tabId);
  return true;
}

function recordSubtitle(tabId, entry) {
  const st = ensureTab(tabId);
  const res = velaUpsertSubtitle(st, entry);
  return Boolean(res?.changed);
}

function rejectSubtitle(tabId, url) {
  const st = tabs.get(tabId);
  if (!st) return false;
  return velaRejectSubtitle(st, url);
}

const UTF8_ENCODER = new TextEncoder();

function buildBoundedCandidates(items) {
  const sorted = Array.from(items.values()).sort((a, b) => (b.capture_seq || 0) - (a.capture_seq || 0));
  const out = [];
  let bytes = 64;
  for (const item of sorted) {
    const safeHeaders = Array.isArray(item.headers)
      ? item.headers.filter((pair) => pair?.[0] && ANALYZE_SAFE_HDR_RE.test(String(pair[0])))
      : [];
    const copy = { ...item, headers: safeHeaders };
    const size = UTF8_ENCODER.encode(JSON.stringify(copy)).length;
    if (bytes + size > MAX_ANALYZE_BYTES) continue;
    bytes += size + 1;
    out.push(copy);
  }
  return out;
}
