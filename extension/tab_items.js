'use strict';

(function (root) {
  function velaNewTabState(pageUrl = '', title = '') {
    return {
      pageUrl,
      title,
      eme: false,
      badgeCount: null,
      version: 0,
      captureSeq: 0,
      items: new Map(),
      subtitles: new Map(),
      rejectedSubtitles: new Set(),
      recentHeaders: new Map()
    };
  }

  function velaSerializeTab(st) {
    return {
      pageUrl: st.pageUrl,
      title: st.title,
      eme: st.eme,
      badgeCount: st.badgeCount,
      version: st.version,
      captureSeq: st.captureSeq || 0,
      items: Array.from(st.items.entries()),
      subtitles: Array.from((st.subtitles || new Map()).entries())
    };
  }

  function velaDeserializeTab(raw) {
    return {
      pageUrl: raw?.pageUrl || '',
      title: raw?.title || '',
      eme: Boolean(raw?.eme),
      badgeCount: typeof raw?.badgeCount === 'number' ? raw.badgeCount : null,
      version: Number.isInteger(raw?.version) ? raw.version : 0,
      captureSeq: Number.isInteger(raw?.captureSeq) ? raw.captureSeq : 0,
      items: new Map(Array.isArray(raw?.items) ? raw.items : []),
      subtitles: new Map(Array.isArray(raw?.subtitles) ? raw.subtitles : []),
      rejectedSubtitles: new Set(),
      recentHeaders: new Map()
    };
  }

  function velaMergeHeaders(baseList, extraList) {
    const byLower = new Map();
    for (const pair of baseList || []) {
      if (pair?.[0] && pair?.[1]) byLower.set(String(pair[0]).toLowerCase(), [pair[0], pair[1]]);
    }
    for (const pair of extraList || []) {
      if (pair?.[0] && pair?.[1]) byLower.set(String(pair[0]).toLowerCase(), [pair[0], pair[1]]);
    }
    return Array.from(byLower.values());
  }

  function velaRememberHeaders(st, url, headers) {
    if (!url || !headers || headers.length === 0) return;
    st.recentHeaders.set(url, velaMergeHeaders(st.recentHeaders.get(url), headers));
    if (st.recentHeaders.size > 50) st.recentHeaders.delete(st.recentHeaders.keys().next().value);
  }

  function velaFrameId(v) {
    return Number.isInteger(v) && v >= 0 ? v : null;
  }

  function velaAddOwner(prevOwners, frameId, documentId) {
    const owners = Array.isArray(prevOwners) ? prevOwners.slice() : [];
    const fid = velaFrameId(frameId);
    if (fid === null) return owners;
    const did = documentId || null;
    if (did === null) {
      if (!owners.some((owner) => owner.frame_id === fid)) {
        owners.push({ frame_id: fid, document_id: null });
      }
      return owners;
    }
    if (owners.some((owner) => owner.frame_id === fid && (owner.document_id ?? null) === did)) {
      return owners;
    }
    const unknownDoc = owners.findIndex(
      (owner) => owner.frame_id === fid && (owner.document_id ?? null) === null
    );
    if (unknownDoc !== -1) {
      owners[unknownDoc] = { frame_id: fid, document_id: did };
      return owners;
    }
    owners.push({ frame_id: fid, document_id: did });
    return owners;
  }

  function velaOwnerMatches(owner, frameId, documentId) {
    return owner.frame_id === frameId
      && (documentId == null || (owner.document_id ?? null) === documentId);
  }

  function velaUpsertCandidate(st, entry) {
    if (!entry.url || velaIsSensitiveUrl(entry.url) || (st.pageUrl && velaIsSensitiveUrl(st.pageUrl))) {
      return null;
    }
    const existed = st.items.has(entry.url);
    const prev = st.items.get(entry.url) || { url: entry.url, headers: [], eme_encrypted: st.eme };
    const nextManifest = entry.manifest_body || prev.manifest_body || null;
    const nextMime = entry.mime_type || prev.mime_type || null;

    if (velaIsNoiseCandidate(entry.url, nextMime, Boolean(nextManifest))) {
      if (existed && !prev.manifest_body) {
        st.items.delete(entry.url);
        return { changed: true, meaningful: true };
      }
      return null;
    }

    const prevSeq = st.captureSeq || 0;
    const bump = !existed || Boolean(entry.manifest_body) || entry.is_request === true;
    if (bump) st.captureSeq = prevSeq + 1;

    let mergedHdrs = velaMergeHeaders(prev.headers, st.recentHeaders.get(entry.base_url || entry.url));
    mergedHdrs = velaMergeHeaders(mergedHdrs, entry.headers);
    const owners = velaAddOwner(prev.owners, entry.frame_id, entry.document_id);
    st.items.set(entry.url, {
      url: entry.url,
      base_url: entry.base_url || prev.base_url || null,
      page_url: entry.page_url || st.pageUrl || null,
      title: entry.title || st.title || prev.title || null,
      mime_type: nextMime,
      headers: mergedHdrs,
      manifest_body: nextManifest,
      eme_encrypted: Boolean(prev.eme_encrypted || entry.eme_encrypted || st.eme),
      owners,
      capture_seq: bump ? st.captureSeq : (prev.capture_seq || 0)
    });
    velaEvictOldestCandidate(st.items, 40);

    const meaningful = !existed
      || (!prev.manifest_body && Boolean(entry.manifest_body))
      || (!prev.mime_type && Boolean(entry.mime_type))
      || (existed && bump && (prev.capture_seq || 0) !== prevSeq);
    return { changed: true, meaningful };
  }

  function velaClearFrameMap(map, frameId, documentId) {
    if (!(map instanceof Map)) return false;
    let removed = false;
    for (const [key, item] of map.entries()) {
      if (!Array.isArray(item.owners)) continue;
      const kept = item.owners.filter((owner) => !velaOwnerMatches(owner, frameId, documentId));
      if (kept.length === item.owners.length) continue;
      removed = true;
      if (kept.length === 0) {
        map.delete(key);
      } else {
        item.owners = kept;
      }
    }
    return removed;
  }

  function velaClearFrameItems(st, frameId, documentId) {
    if (!st || !Number.isInteger(frameId)) return false;
    const itemRemoved = velaClearFrameMap(st.items, frameId, documentId);
    const subRemoved = velaClearFrameMap(st.subtitles, frameId, documentId);
    return itemRemoved || subRemoved;
  }

  function velaClearTabItems(st) {
    if (!st) return false;
    const hadItems = st.items.size > 0;
    const hadSubs = (st.subtitles?.size || 0) > 0;
    const hadRej = (st.rejectedSubtitles?.size || 0) > 0;
    if (!hadItems && !hadSubs && !hadRej) return false;
    st.items = new Map();
    st.subtitles = new Map();
    st.rejectedSubtitles = new Set();
    return true;
  }

  root.velaNewTabState = velaNewTabState;
  root.velaSerializeTab = velaSerializeTab;
  root.velaDeserializeTab = velaDeserializeTab;
  root.velaMergeHeaders = velaMergeHeaders;
  root.velaRememberHeaders = velaRememberHeaders;
  root.velaFrameId = velaFrameId;
  root.velaAddOwner = velaAddOwner;
  root.velaOwnerMatches = velaOwnerMatches;
  root.velaUpsertCandidate = velaUpsertCandidate;
  root.velaClearFrameItems = velaClearFrameItems;
  root.velaClearTabItems = velaClearTabItems;

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = {
      velaNewTabState,
      velaSerializeTab,
      velaDeserializeTab,
      velaMergeHeaders,
      velaRememberHeaders,
      velaFrameId,
      velaAddOwner,
      velaOwnerMatches,
      velaUpsertCandidate,
      velaClearFrameItems,
      velaClearTabItems
    };
  }
})(typeof globalThis !== 'undefined' ? globalThis : self);
