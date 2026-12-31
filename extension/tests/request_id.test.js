'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

const R = require('../request_id.js');

function createMemorySessionStorage(seed = {}) {
  const map = new Map(Object.entries(seed));
  return {
    map,
    async get(key) {
      if (key === null || key === undefined) {
        return Object.fromEntries(map.entries());
      }
      if (typeof key === 'string') {
        return map.has(key) ? { [key]: map.get(key) } : {};
      }
      return {};
    },
    async set(obj) {
      for (const [k, v] of Object.entries(obj)) {
        map.set(k, structuredClone(v));
      }
    },
    async remove(keys) {
      const list = Array.isArray(keys) ? keys : [keys];
      for (const k of list) {
        map.delete(k);
      }
    }
  };
}

test('velaSendEnqueueWithIdempotency generates valid request_id and clears pending record on success', async () => {
  const storage = createMemorySessionStorage();
  const sent = [];
  const res = await R.velaSendEnqueueWithIdempotency(
    {
      op: 'enqueue_media',
      source_url: 'https://cdn.example.com/video.mp4',
      action: 'download'
    },
    async (msg) => {
      sent.push(msg);
      return { op: 'enqueued', inbox_id: 'inbox-1', action: 'download', is_drm: false, vela_launched: true };
    },
    storage
  );

  assert.equal(sent.length, 1);
  assert.match(sent[0].request_id, /^[A-Za-z0-9._-]{8,128}$/);
  assert.equal(res.op, 'enqueued');
  assert.equal(res.request_id, sent[0].request_id);
  assert.equal(storage.map.size, 0);
});

test('lost native response triggers retry with the exact same request_id and succeeds cleanly', async () => {
  const storage = createMemorySessionStorage();
  const sentIds = [];
  let attempt = 0;

  const res = await R.velaSendEnqueueWithIdempotency(
    {
      op: 'enqueue_media',
      source_url: 'https://cdn.example.com/hls/master.m3u8',
      action: 'download',
      request_id: 'req_fixed_retry_01'
    },
    async (msg) => {
      attempt += 1;
      sentIds.push(msg.request_id);
      if (attempt === 1) {
        return { op: 'error', code: 'host_unavailable', message: 'Native host exited.' };
      }
      return { op: 'enqueued', inbox_id: 'inbox-same', action: 'download', is_drm: false, vela_launched: true };
    },
    storage
  );

  assert.deepEqual(sentIds, ['req_fixed_retry_01', 'req_fixed_retry_01']);
  assert.equal(res.op, 'enqueued');
  assert.equal(res.inbox_id, 'inbox-same');
  assert.equal(storage.map.size, 0);
});

test('service worker restart replays unconfirmed enqueue from session storage with the exact same request_id', async () => {
  const storage = createMemorySessionStorage();
  const sentBeforeCrash = [];

  // Simulate service worker sending request, native response lost on both attempts, then worker dies.
  const firstRes = await R.velaSendEnqueueWithIdempotency(
    {
      op: 'enqueue_media',
      source_url: 'https://cdn.example.com/ep1.m3u8',
      action: 'preview',
      request_id: 'req_sw_restart_42'
    },
    async (msg) => {
      sentBeforeCrash.push(msg.request_id);
      return { op: 'error', code: 'host_unavailable', message: 'Disconnected' };
    },
    storage,
    { now: () => 1_000_000 }
  );

  assert.equal(firstRes.op, 'error');
  assert.equal(firstRes.code, 'host_unavailable');
  assert.deepEqual(sentBeforeCrash, ['req_sw_restart_42', 'req_sw_restart_42']);
  assert.equal(storage.map.size, 1, 'unconfirmed request must remain persisted across SW restart');

  // New service worker boots up 5 seconds later and replays pending enqueues.
  const replayed = [];
  const replayResults = await R.velaReplayPendingEnqueues(
    async (msg) => {
      replayed.push(msg);
      return { op: 'enqueued', inbox_id: 'inbox-replayed', action: 'preview', is_drm: false, vela_launched: true };
    },
    storage,
    { now: () => 1_005_000 }
  );

  assert.equal(replayed.length, 1);
  assert.equal(replayed[0].request_id, 'req_sw_restart_42');
  assert.equal(replayResults.length, 1);
  assert.equal(replayResults[0].cleared, true);
  assert.equal(storage.map.size, 0, 'confirmed replay must remove pending entry');
});

test('expired pending enqueues are pruned on service worker restart without replaying stale requests', async () => {
  const storage = createMemorySessionStorage({
    pending_enqueue_req_old: {
      request_id: 'req_old',
      message: { op: 'enqueue_media', source_url: 'https://cdn.example.com/old.mp4', action: 'download', request_id: 'req_old' },
      created_at: 10_000
    }
  });
  let calls = 0;
  const results = await R.velaReplayPendingEnqueues(
    async () => {
      calls += 1;
      return { op: 'enqueued' };
    },
    storage,
    { now: () => 10_000 + R.VELA_PENDING_ENQUEUE_TTL_MS + 1 }
  );

  assert.equal(calls, 0);
  assert.deepEqual(results, []);
  assert.equal(storage.map.size, 0);
});

test('action tracker reuses request_id on lost-response retry and allocates distinct ids for two deliberate sends', () => {
  let seq = 0;
  const tracker = R.velaCreateActionRequestTracker(() => `req_seq_${++seq}`);
  const actionKey = '7:download:https://cdn.example.com/v.mp4';

  // First click fails with lost response -> retry reuses exact same request_id
  const id1 = tracker.nextRequestId(actionKey);
  assert.equal(id1, 'req_seq_1');
  tracker.recordResult(actionKey, id1, { op: 'error', code: 'host_unavailable' });

  const id1Retry = tracker.nextRequestId(actionKey);
  assert.equal(id1Retry, id1);
  tracker.recordResult(actionKey, id1Retry, { op: 'enqueued', inbox_id: 'i-1' });

  // Second deliberate click after success -> brand new request_id
  const id2 = tracker.nextRequestId(actionKey);
  assert.equal(id2, 'req_seq_2');
  assert.notEqual(id2, id1);
});

test('terminal error clears pending storage immediately instead of replaying invalid request', async () => {
  const storage = createMemorySessionStorage();
  let calls = 0;
  const res = await R.velaSendEnqueueWithIdempotency(
    {
      op: 'enqueue_media',
      source_url: 'https://accounts.google.com/v.mp4',
      action: 'download',
      request_id: 'req_terminal_1'
    },
    async () => {
      calls += 1;
      return { op: 'error', code: 'sensitive_domain', message: 'blocked' };
    },
    storage
  );

  assert.equal(calls, 1);
  assert.equal(res.code, 'sensitive_domain');
  assert.equal(storage.map.size, 0);
});
