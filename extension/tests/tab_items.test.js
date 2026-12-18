'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

require('../privacy.js');
require('../filters.js');
const T = require('../tab_items.js');

const PAGE_URL = 'https://watch.example.com/episode/1';
const FEED_URL = 'https://cdn.example.com/hls/master.m3u8';
const HLS = '#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nseg-1.ts\n';

function stateWithTwoFrameOwners() {
  const st = T.velaNewTabState(PAGE_URL, 'Bölüm 1');
  T.velaUpsertCandidate(st, {
    url: FEED_URL,
    frame_id: 11,
    document_id: 'docA',
    manifest_body: HLS,
    is_request: true
  });
  T.velaUpsertCandidate(st, {
    url: FEED_URL,
    frame_id: 12,
    document_id: 'docB',
    is_request: true
  });
  return st;
}

test('ayni URL iki iframe sahibindeyken 12 kapaninca aday kalir, 11 kapaninca silinir', () => {
  const st = stateWithTwoFrameOwners();
  assert.equal(st.items.size, 1);
  assert.deepEqual(st.items.get(FEED_URL).owners, [
    { frame_id: 11, document_id: 'docA' },
    { frame_id: 12, document_id: 'docB' }
  ]);

  assert.equal(T.velaClearFrameItems(st, 12, 'docB'), true);
  assert.equal(st.items.has(FEED_URL), true);
  assert.deepEqual(st.items.get(FEED_URL).owners, [{ frame_id: 11, document_id: 'docA' }]);

  assert.equal(T.velaClearFrameItems(st, 11, 'docA'), true);
  assert.equal(st.items.size, 0);
  assert.equal(T.velaClearFrameItems(st, 11, 'docA'), false);
});

test('documentId olmadan frame kapsamli temizlik yalnizca o frame sahipligini kaldirir', () => {
  const st = stateWithTwoFrameOwners();

  assert.equal(T.velaClearFrameItems(st, 12, null), true);
  assert.equal(st.items.has(FEED_URL), true);
  assert.deepEqual(st.items.get(FEED_URL).owners, [{ frame_id: 11, document_id: 'docA' }]);

  assert.equal(T.velaClearFrameItems(st, 11, null), true);
  assert.equal(st.items.size, 0);
});

test('velaSerializeTab/velaDeserializeTab sahip kümesini ve base_url alanini korur', () => {
  const st = stateWithTwoFrameOwners();
  T.velaUpsertCandidate(st, {
    url: FEED_URL,
    base_url: PAGE_URL,
    frame_id: 12,
    document_id: 'docB'
  });

  const restored = T.velaDeserializeTab(JSON.parse(JSON.stringify(T.velaSerializeTab(st))));
  const item = restored.items.get(FEED_URL);
  assert.deepEqual(item.owners, [
    { frame_id: 11, document_id: 'docA' },
    { frame_id: 12, document_id: 'docB' }
  ]);
  assert.equal(item.base_url, PAGE_URL);
  assert.equal('frame_id' in item, false);
  assert.equal('document_id' in item, false);

  assert.equal(T.velaClearFrameItems(restored, 12, 'docB'), true);
  assert.equal(restored.items.has(FEED_URL), true);
  assert.equal(T.velaClearFrameItems(restored, 11, 'docA'), true);
  assert.equal(restored.items.size, 0);
});

test('ayni frame icin documentId bilinmeyen rapor sonradan gelen documentId ile tek sahipte birlesir', () => {
  const st = T.velaNewTabState(PAGE_URL, 'Bölüm 1');
  T.velaUpsertCandidate(st, { url: FEED_URL, frame_id: 11, is_request: true });
  T.velaUpsertCandidate(st, {
    url: FEED_URL,
    frame_id: 11,
    document_id: 'docA',
    manifest_body: HLS,
    is_request: true
  });

  assert.deepEqual(st.items.get(FEED_URL).owners, [{ frame_id: 11, document_id: 'docA' }]);
  assert.equal(T.velaClearFrameItems(st, 11, 'docA'), true);
  assert.equal(st.items.size, 0);
});

test('documentId bilinmeyen sonraki rapor ayni frame sahibini cogaltmaz', () => {
  const st = T.velaNewTabState(PAGE_URL, 'Bölüm 1');
  T.velaUpsertCandidate(st, {
    url: FEED_URL,
    frame_id: 11,
    document_id: 'docA',
    manifest_body: HLS,
    is_request: true
  });
  T.velaUpsertCandidate(st, { url: FEED_URL, frame_id: 11, is_request: true });

  assert.deepEqual(st.items.get(FEED_URL).owners, [{ frame_id: 11, document_id: 'docA' }]);
  assert.equal(T.velaClearFrameItems(st, 11, 'docA'), true);
  assert.equal(st.items.size, 0);
});
