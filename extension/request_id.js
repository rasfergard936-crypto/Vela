'use strict';

(function (root) {
  const VELA_PENDING_ENQUEUE_PREFIX = 'pending_enqueue_';
  const VELA_PENDING_ENQUEUE_TTL_MS = 5 * 60 * 1000;

  function velaGenerateRequestId() {
    if (root.crypto && typeof root.crypto.randomUUID === 'function') {
      return `req_${root.crypto.randomUUID()}`;
    }
    if (root.crypto && typeof root.crypto.getRandomValues === 'function') {
      const bytes = new Uint8Array(16);
      root.crypto.getRandomValues(bytes);
      const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
      return `req_${hex}`;
    }
    return `req_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 12)}`;
  }

  function velaIsRetryableNativeError(resp) {
    return !resp || (resp.op === 'error' && resp.code === 'host_unavailable');
  }

  function pendingKey(requestId) {
    return `${VELA_PENDING_ENQUEUE_PREFIX}${requestId}`;
  }

  async function savePending(sessionStorage, requestId, message, now) {
    if (!sessionStorage || typeof sessionStorage.set !== 'function') return;
    try {
      await sessionStorage.set({
        [pendingKey(requestId)]: {
          request_id: requestId,
          message,
          created_at: now
        }
      });
    } catch {}
  }

  async function clearPending(sessionStorage, requestId) {
    if (!sessionStorage || typeof sessionStorage.remove !== 'function') return;
    try {
      await sessionStorage.remove(pendingKey(requestId));
    } catch {}
  }

  async function velaSendEnqueueWithIdempotency(boundedMsg, sendNativeFn, sessionStorage, opts = {}) {
    const now = typeof opts.now === 'function' ? opts.now() : Date.now();
    const maxRetries = typeof opts.maxRetries === 'number' ? opts.maxRetries : 1;
    const rawId = typeof boundedMsg?.request_id === 'string' ? boundedMsg.request_id.trim() : '';
    const requestId = rawId || velaGenerateRequestId();
    const msg = { ...boundedMsg, request_id: requestId };

    await savePending(sessionStorage, requestId, msg, now);

    let lastResp = null;
    for (let attempt = 0; attempt <= maxRetries; attempt += 1) {
      lastResp = await sendNativeFn(msg);
      if (!velaIsRetryableNativeError(lastResp)) {
        await clearPending(sessionStorage, requestId);
        return { ...lastResp, request_id: requestId };
      }
    }

    return {
      ...(lastResp || {
        op: 'error',
        code: 'host_unavailable',
        message: 'Vela köprüsü yanıt vermedi.'
      }),
      request_id: requestId
    };
  }

  async function velaReplayPendingEnqueues(sendNativeFn, sessionStorage, opts = {}) {
    if (!sessionStorage || typeof sessionStorage.get !== 'function') return [];
    const now = typeof opts.now === 'function' ? opts.now() : Date.now();
    const ttlMs = typeof opts.ttlMs === 'number' ? opts.ttlMs : VELA_PENDING_ENQUEUE_TTL_MS;
    let stored;
    try {
      stored = await sessionStorage.get(null);
    } catch {
      return [];
    }
    const entries = [];
    const expiredKeys = [];
    for (const [key, val] of Object.entries(stored || {})) {
      if (!key.startsWith(VELA_PENDING_ENQUEUE_PREFIX)) continue;
      if (!val || typeof val.request_id !== 'string' || !val.message) {
        expiredKeys.push(key);
        continue;
      }
      if (now - (val.created_at || 0) > ttlMs) {
        expiredKeys.push(key);
        continue;
      }
      entries.push({ key, ...val });
    }
    if (expiredKeys.length > 0 && typeof sessionStorage.remove === 'function') {
      try {
        await sessionStorage.remove(expiredKeys);
      } catch {}
    }

    entries.sort((a, b) => (a.created_at || 0) - (b.created_at || 0));
    const results = [];
    for (const entry of entries) {
      const msg = { ...entry.message, request_id: entry.request_id };
      const response = await sendNativeFn(msg);
      const cleared = !velaIsRetryableNativeError(response);
      if (cleared) {
        await clearPending(sessionStorage, entry.request_id);
      }
      results.push({ request_id: entry.request_id, response, cleared });
    }
    return results;
  }

  function velaCreateActionRequestTracker(generateIdFn = velaGenerateRequestId) {
    const retryIds = new Map();
    return {
      nextRequestId(actionKey) {
        if (retryIds.has(actionKey)) {
          return retryIds.get(actionKey);
        }
        return generateIdFn();
      },
      recordResult(actionKey, requestId, resp) {
        if (velaIsRetryableNativeError(resp)) {
          retryIds.set(actionKey, requestId);
        } else {
          retryIds.delete(actionKey);
        }
      },
      clear(actionKey) {
        retryIds.delete(actionKey);
      }
    };
  }

  root.VELA_PENDING_ENQUEUE_PREFIX = VELA_PENDING_ENQUEUE_PREFIX;
  root.VELA_PENDING_ENQUEUE_TTL_MS = VELA_PENDING_ENQUEUE_TTL_MS;
  root.velaGenerateRequestId = velaGenerateRequestId;
  root.velaIsRetryableNativeError = velaIsRetryableNativeError;
  root.velaSendEnqueueWithIdempotency = velaSendEnqueueWithIdempotency;
  root.velaReplayPendingEnqueues = velaReplayPendingEnqueues;
  root.velaCreateActionRequestTracker = velaCreateActionRequestTracker;

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = {
      VELA_PENDING_ENQUEUE_PREFIX,
      VELA_PENDING_ENQUEUE_TTL_MS,
      velaGenerateRequestId,
      velaIsRetryableNativeError,
      velaSendEnqueueWithIdempotency,
      velaReplayPendingEnqueues,
      velaCreateActionRequestTracker
    };
  }
})(typeof globalThis !== 'undefined' ? globalThis : self);
