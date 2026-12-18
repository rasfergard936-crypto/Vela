'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

require('../privacy.js');
require('../filters.js');
const T = require('../tab_items.js');

test('sub_frame temizligi yalnizca hedef frame adaylarini siler ve sayfa bilgisini korur', () => {
  const st = T.velaNewTabState('https://dizi.example.com/bolum/1', 'Bölüm 1');

  T.velaUpsertCandidate(st, {
    url: 'https://cdn.example.org/main/master.m3u8',
    frame_id: 0,
    document_id: 'doc0',
    is_request: true
  });
  T.velaUpsertCandidate(st, {
    url: 'https://player.example.net/v1/master.m3u8',
    frame_id: 5,
    document_id: 'docA',
    is_request: true
  });
  T.velaUpsertCandidate(st, {
    url: 'https://player.example.net/v2/master.m3u8',
    frame_id: 8,
    document_id: 'docC',
    is_request: true
  });

  assert.equal(T.velaClearFrameItems(st, 5, null), true);
  assert.equal(st.items.has('https://cdn.example.org/main/master.m3u8'), true);
  assert.equal(st.items.has('https://player.example.net/v1/master.m3u8'), false);
  assert.equal(st.items.has('https://player.example.net/v2/master.m3u8'), true);

  assert.equal(T.velaClearFrameItems(st, 5, null), false);
  assert.equal(st.pageUrl, 'https://dizi.example.com/bolum/1');
  assert.equal(st.title, 'Bölüm 1');
});

test('pagehide yalnizca eslesen (frameId, documentId) adaylarini siler', () => {
  const st = T.velaNewTabState('https://dizi.example.com/bolum/2', 'Bölüm 2');

  T.velaUpsertCandidate(st, {
    url: 'https://player.example.net/old/play.m3u8',
    frame_id: 5,
    document_id: 'docA',
    is_request: true
  });
  T.velaUpsertCandidate(st, {
    url: 'https://player.example.net/new/play.m3u8',
    frame_id: 5,
    document_id: 'docB',
    is_request: true
  });

  assert.equal(T.velaClearFrameItems(st, 5, 'docA'), true);
  assert.equal(st.items.has('https://player.example.net/old/play.m3u8'), false);
  assert.equal(st.items.has('https://player.example.net/new/play.m3u8'), true);
});

test('ayni belgede yeni istek veya manifest gelisinde capture_seq artar, mime tamamlamasi sira sicratmaz', () => {
  const st = T.velaNewTabState('https://dizi.example.com/bolum/3', 'Bölüm 3');
  const url1 = 'https://cdn.example.org/ep/10328/play.m3u8';
  const url2 = 'https://cdn.example.org/ep/10328_tr/play.m3u8';

  const r1 = T.velaUpsertCandidate(st, {
    url: url1,
    frame_id: 0,
    document_id: 'doc0',
    is_request: true
  });
  assert.equal(r1.changed, true);
  assert.equal(st.items.get(url1).capture_seq, 1);

  const r2 = T.velaUpsertCandidate(st, {
    url: url2,
    frame_id: 0,
    document_id: 'doc0',
    is_request: true
  });
  assert.equal(r2.changed, true);
  assert.ok(st.items.get(url2).capture_seq > st.items.get(url1).capture_seq);

  const r3 = T.velaUpsertCandidate(st, {
    url: url1,
    frame_id: 0,
    document_id: 'doc0',
    is_request: true
  });
  assert.equal(r3.meaningful, true);
  assert.ok(st.items.get(url1).capture_seq > st.items.get(url2).capture_seq);

  const seqBeforeMime = st.items.get(url2).capture_seq;
  T.velaUpsertCandidate(st, {
    url: url2,
    mime_type: 'application/vnd.apple.mpegurl'
  });
  assert.equal(st.items.get(url2).capture_seq, seqBeforeMime);

  const rManifest = T.velaUpsertCandidate(st, {
    url: url2,
    manifest_body: '#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:4,\nseg.ts\n'
  });
  assert.equal(rManifest.meaningful, true);
  assert.ok(st.items.get(url2).capture_seq > st.items.get(url1).capture_seq);

  const roundtrip = T.velaDeserializeTab(JSON.parse(JSON.stringify(T.velaSerializeTab(st))));
  assert.equal(roundtrip.captureSeq, st.captureSeq);
  assert.deepEqual(roundtrip.items.get(url2).owners, [{ frame_id: 0, document_id: 'doc0' }]);
  assert.equal(roundtrip.items.get(url2).capture_seq, st.items.get(url2).capture_seq);
});

test('eski oturumdan frame_id olmadan hydrate edilen adaylar sub_frame temizliginde korunur', () => {
  const legacySerialized = {
    pageUrl: 'https://dizi.example.com/bolum/5',
    title: 'Bölüm 5',
    eme: false,
    badgeCount: null,
    version: 2,
    items: [[
      'https://cdn.example.org/legacy/play.m3u8',
      {
        url: 'https://cdn.example.org/legacy/play.m3u8',
        headers: [],
        manifest_body: '#EXTM3U\n#EXTINF:4,\nseg.ts\n',
        eme_encrypted: false
      }
    ]],
    recentHeaders: []
  };
  const st = T.velaDeserializeTab(legacySerialized);
  const legacyUrl = 'https://cdn.example.org/legacy/play.m3u8';
  assert.equal(st.items.get(legacyUrl).owners, undefined);
  assert.equal(st.captureSeq, 0);

  assert.equal(T.velaClearFrameItems(st, 5, null), false);
  assert.equal(st.items.has(legacyUrl), true);

  T.velaUpsertCandidate(st, {
    url: 'https://player.example.net/iframe/play.m3u8',
    frame_id: 5,
    document_id: 'docFrame',
    is_request: true
  });
  assert.equal(T.velaClearFrameItems(st, 5, 'docFrame'), true);
  assert.equal(st.items.has(legacyUrl), true);

  const updated = T.velaUpsertCandidate(st, {
    url: legacyUrl,
    frame_id: 7,
    document_id: 'docNew',
    is_request: true
  });
  assert.equal(updated.changed, true);
  assert.deepEqual(st.items.get(legacyUrl).owners, [{ frame_id: 7, document_id: 'docNew' }]);
  assert.ok(st.items.get(legacyUrl).capture_seq > 0);
});

test('velaClearTabItems adaylari temizlerken pageUrl, title, eme ve captureSeq korunur', () => {
  const st = T.velaNewTabState('https://dizi.example.com/bolum/4', 'Bölüm 4');
  st.eme = true;
  T.velaUpsertCandidate(st, {
    url: 'https://cdn.example.org/ep/play.m3u8',
    frame_id: 0,
    document_id: 'doc0',
    is_request: true
  });
  const prevSeq = st.captureSeq;

  assert.equal(T.velaClearTabItems(st), true);
  assert.equal(st.items.size, 0);
  assert.equal(st.pageUrl, 'https://dizi.example.com/bolum/4');
  assert.equal(st.title, 'Bölüm 4');
  assert.equal(st.eme, true);
  assert.equal(st.captureSeq, prevSeq);
  assert.equal(T.velaClearTabItems(st), false);
});
