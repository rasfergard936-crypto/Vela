'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

require('../privacy.js');
require('../filters.js');
const T = require('../tab_items.js');
const S = require('../subtitles.js');

const HOOK_SOURCE = fs.readFileSync(path.join(__dirname, '..', 'page-hook.js'), 'utf8');
const PAGE_URL = 'https://watch.example.com/tv/60059/watch?season=5&episode=1';
const tick = () => new Promise((resolve) => setImmediate(resolve));

function loadPageHookWithDom({ pageUrl = PAGE_URL, fetchBody = '', fetchCt = 'text/vtt', tracks = [] } = {}) {
  const messages = [];
  let mutationCb = null;

  class FakeURL extends URL {}
  FakeURL.createObjectURL = () => `blob:${pageUrl}/created-1`;

  class FakeXHR {
    constructor() {
      this.status = 0;
      this.responseType = '';
      this.responseText = '';
      this.responseURL = '';
      this._onLoad = null;
      this._requestUrl = '';
    }
    open(_method, url) { this._requestUrl = url; }
    addEventListener(type, listener) { if (type === 'load') this._onLoad = listener; }
    send() {
      this.status = 200;
      this.responseURL = this._requestUrl;
      this.responseText = fetchBody;
      if (this._onLoad) this._onLoad();
    }
  }

  class FakeMutationObserver {
    constructor(cb) { mutationCb = cb; }
    observe() {}
    disconnect() {}
  }

  const fakeDoc = {
    readyState: 'complete',
    documentElement: {},
    addEventListener() {},
    querySelectorAll: (sel) => (sel === 'track' ? tracks : [])
  };

  const sandbox = {
    location: { href: pageUrl },
    document: fakeDoc,
    MutationObserver: FakeMutationObserver,
    postMessage: (message) => messages.push(message),
    URL: FakeURL,
    Blob,
    XMLHttpRequest: FakeXHR,
    fetch: async (input) => {
      const url = typeof input === 'string' ? input : input.url;
      return {
        ok: true,
        url,
        headers: { get: (name) => (name.toLowerCase() === 'content-type' ? fetchCt : null) },
        clone: () => ({ text: async () => fetchBody })
      };
    }
  };

  vm.createContext(sandbox);
  vm.runInContext('globalThis.window = globalThis;', sandbox);
  vm.runInContext(HOOK_SOURCE, sandbox, { filename: 'page-hook.js' });

  const emitMutation = (addedNodes) => {
    if (mutationCb) mutationCb([{ type: 'childList', addedNodes }]);
  };
  const payloadsOf = (kind) => messages
    .filter((m) => m && m.__velaPageHook && m.payload && m.payload.kind === kind)
    .map((m) => m.payload);
  return { sandbox, payloadsOf, emitMutation };
}

function loadBackground() {
  const listeners = {};
  const nativeMessages = [];
  const sessionWrites = [];
  const sandbox = {
    console,
    URL,
    Map,
    Set,
    Array,
    Object,
    Promise,
    Date,
    Number,
    Boolean,
    String,
    RegExp,
    JSON,
    Math,
    TextEncoder,
    importScripts: (...files) => {
      for (const f of files) {
        const code = fs.readFileSync(path.join(__dirname, '..', f), 'utf8');
        vm.runInContext(code, ctx, { filename: f });
      }
    },
    chrome: {
      runtime: {
        id: 'a'.repeat(32),
        onMessage: { addListener: (fn) => { listeners.onMessage = fn; } },
        sendNativeMessage: (_host, msg, cb) => {
          nativeMessages.push(msg);
          if (msg.op === 'ping') cb({ op: 'pong' });
          else cb({ op: 'enqueued', inbox_id: 'in-1', action: msg.action, is_drm: false });
        },
        sendMessage: () => Promise.resolve()
      },
      action: {
        setBadgeText: () => Promise.resolve(),
        setBadgeBackgroundColor: () => Promise.resolve()
      },
      tabs: {
        query: async () => [{ id: 10, url: PAGE_URL, title: 'Better Call Saul' }],
        onUpdated: { addListener: (fn) => { listeners.onUpdated = fn; } },
        onRemoved: { addListener: (fn) => { listeners.onRemoved = fn; } }
      },
      storage: {
        session: {
          get: async () => ({}),
          set: async (obj) => { sessionWrites.push(JSON.parse(JSON.stringify(obj))); },
          remove: async () => {}
        }
      },
      webRequest: {
        onBeforeRequest: {
          addListener: (fn, filter) => {
            if (filter?.types?.includes('sub_frame')) listeners.onSubFrame = fn;
            else listeners.onMainFrame = fn;
          }
        },
        onBeforeSendHeaders: { addListener: (fn) => { listeners.onBeforeSendHeaders = fn; } },
        onHeadersReceived: { addListener: (fn) => { listeners.onHeadersReceived = fn; } }
      },
      scripting: { executeScript: async () => {} }
    }
  };
  const ctx = vm.createContext(sandbox);
  const bgCode = fs.readFileSync(path.join(__dirname, '..', 'background.js'), 'utf8');
  vm.runInContext(bgCode, ctx, { filename: 'background.js' });
  return { ctx, listeners, nativeMessages, sessionWrites };
}

test('vtt ve srt medya aday listesine girmez, yalnizca st.subtitles havuzuna girer', () => {
  const st = T.velaNewTabState(PAGE_URL, 'BCS');
  const mediaRes = T.velaUpsertCandidate(st, {
    url: 'https://cdn.example.com/subs/tr.vtt',
    mime_type: 'text/vtt',
    frame_id: 5,
    document_id: 'doc5'
  });
  assert.equal(mediaRes, null);
  assert.equal(st.items.size, 0);
  assert.equal(require('../filters.js').velaCountDisplayableItems(st.items), 0);

  const subRes = S.velaUpsertSubtitle(st, {
    url: 'https://cdn.example.com/subs/tr.vtt',
    lang: 'tr',
    label: 'Türkçe',
    source: 'track',
    frame_id: 5,
    document_id: 'doc5'
  });
  assert.ok(subRes && subRes.changed);
  assert.equal(st.items.size, 0);
  assert.equal(st.subtitles.size, 1);
});

test('HLS parcali vtt ve thumbnail vtt URLleri reddedilir, tekil sidecarlar kabul edilir', () => {
  for (const bad of [
    'https://cdn.example.com/hls/seg_001.vtt',
    'https://cdn.example.com/hls/segment-12.vtt',
    'https://cdn.example.com/hls/chunk004.vtt',
    'https://cdn.example.com/hls/00001.vtt',
    'https://cdn.example.com/hls/0.vtt',
    'https://cdn.example.com/hls/42.vtt',
    'https://cdn.example.com/thumbs/thumbnails.vtt',
    'https://cdn.example.com/thumbs/sprites.vtt',
    'https://cdn.example.com/thumbs/storyboard.vtt'
  ]) {
    assert.equal(S.velaIsHlsSubtitleSegmentUrl(bad), true, `expected reject for ${bad}`);
  }
  for (const good of [
    'https://sub.wyzie.ru/c/19548321.vtt',
    'https://cdn.example.com/subs/tr.vtt',
    'https://cdn.example.com/subs/1234.srt',
    'https://api.example.com/subtitle?id=99&lang=tr'
  ]) {
    assert.equal(S.velaIsHlsSubtitleSegmentUrl(good), false, `expected accept for ${good}`);
  }
});

test('page-hook: X-TIMESTAMP-MAP ve xywh reddedilir, temiz VTT/SRT ve DOM track yakalanir', async () => {
  const hlsVtt = 'WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000\n\n00:00:00.000 --> 00:00:02.000\nHi\n';
  const h1 = loadPageHookWithDom({ fetchBody: hlsVtt, fetchCt: 'text/vtt' });
  await h1.sandbox.fetch('https://cdn.example.com/hls/sub_part.vtt');
  await tick();
  assert.equal(h1.payloadsOf('subtitle').length, 0);
  assert.equal(h1.payloadsOf('subtitle_reject').length, 1);

  const spriteVtt = 'WEBVTT\n\n00:00:00.000 --> 00:00:05.000\nsprite.jpg#xywh=0,0,160,90\n';
  const h2 = loadPageHookWithDom({ fetchBody: spriteVtt, fetchCt: 'text/vtt' });
  await h2.sandbox.fetch('https://cdn.example.com/sprites/preview.vtt');
  await tick();
  assert.equal(h2.payloadsOf('subtitle').length, 0);
  assert.equal(h2.payloadsOf('subtitle_reject').length, 1);

  const cleanVtt = 'WEBVTT\n\n00:00:00.200 --> 00:00:01.800\nMerhaba\n';
  const h3 = loadPageHookWithDom({ fetchBody: cleanVtt, fetchCt: 'text/vtt' });
  await h3.sandbox.fetch('https://cdn.example.com/subs/tr.vtt');
  await h3.sandbox.fetch(`blob:${PAGE_URL}/sub-blob`);
  await tick();
  assert.equal(h3.payloadsOf('subtitle').length, 1);
  assert.equal(h3.payloadsOf('subtitle')[0].url, 'https://cdn.example.com/subs/tr.vtt');
  assert.equal(h3.payloadsOf('subtitle')[0].format, 'vtt');

  const cleanSrt = '1\n00:00:01,000 --> 00:00:03,000\nHello\n';
  const h4 = loadPageHookWithDom({ fetchBody: cleanSrt, fetchCt: 'text/plain' });
  const xhr = new h4.sandbox.XMLHttpRequest();
  xhr.open('GET', 'https://cdn.example.com/subs/en.srt');
  xhr.send();
  await tick();
  assert.equal(h4.payloadsOf('subtitle').length, 1);
  assert.equal(h4.payloadsOf('subtitle')[0].format, 'srt');

  const makeTrack = (kind, srclang, label, src) => ({
    tagName: 'TRACK',
    kind,
    srclang,
    label,
    src,
    getAttribute: (k) => ({ kind, srclang, label, src }[k] || null),
    querySelectorAll: () => []
  });
  const h5 = loadPageHookWithDom({
    tracks: [
      makeTrack('subtitles', 'tr', 'Türkçe', '/subs/ep1.vtt'),
      makeTrack('thumbnails', '', 'Thumbs', '/thumbs.vtt')
    ]
  });
  assert.equal(h5.payloadsOf('subtitle').length, 1);
  assert.equal(h5.payloadsOf('subtitle')[0].url, 'https://watch.example.com/subs/ep1.vtt');
  assert.equal(h5.payloadsOf('subtitle')[0].lang, 'tr');
  assert.equal(h5.payloadsOf('subtitle')[0].label, 'Türkçe');
  assert.equal(h5.payloadsOf('subtitle')[0].source, 'track');
  assert.equal(h5.payloadsOf('subtitle_reject').length, 1);
  assert.equal(h5.payloadsOf('subtitle_reject')[0].url, 'https://watch.example.com/thumbs.vtt');

  h5.emitMutation([makeTrack('captions', 'en', 'English', 'https://sub.example.com/en.vtt')]);
  assert.equal(h5.payloadsOf('subtitle').length, 2);
  assert.equal(h5.payloadsOf('subtitle')[1].url, 'https://sub.example.com/en.vtt');
});

test('frame temizligi, serialize/deserialize, gizlilik ve subtitle_reject calisir', () => {
  const st = T.velaNewTabState(PAGE_URL, 'BCS');
  S.velaUpsertSubtitle(st, { url: 'https://sub.example.com/top.vtt', lang: 'en', frame_id: 0, document_id: 'doc0', source: 'network' });
  S.velaUpsertSubtitle(st, { url: 'https://sub.example.com/f5.vtt', lang: 'tr', frame_id: 5, document_id: 'doc5', source: 'network', headers: [['Referer', 'https://embed.example.com/']] });
  S.velaUpsertSubtitle(st, { url: 'https://sub.example.com/f9.vtt', lang: 'de', frame_id: 9, document_id: 'doc9', source: 'network' });

  // Track zenginlestirme: Referer korunur, lang/label/source guncellenir
  S.velaUpsertSubtitle(st, { url: 'https://sub.example.com/f5.vtt', lang: 'tr', label: 'Türkçe', frame_id: 5, document_id: 'doc5', source: 'track' });
  const merged = st.subtitles.get('https://sub.example.com/f5.vtt');
  assert.equal(merged.source, 'track');
  assert.equal(merged.label, 'Türkçe');
  assert.deepEqual(merged.headers, [['Referer', 'https://embed.example.com/']]);

  // Serialize/deserialize owners ve subtitles korur, recentHeaders sizdirmaz
  T.velaRememberHeaders(st, 'https://secret.example/a', [['Cookie', 'bad=1']]);
  const raw = JSON.parse(JSON.stringify(T.velaSerializeTab(st)));
  assert.equal('recentHeaders' in raw, false);
  const restored = T.velaDeserializeTab(raw);
  assert.equal(restored.subtitles.size, 3);

  // Frame 5 temizlenince yalnizca f5 silinir
  assert.equal(T.velaClearFrameItems(restored, 5, 'doc5'), true);
  assert.equal(restored.subtitles.has('https://sub.example.com/f5.vtt'), false);
  assert.equal(restored.subtitles.has('https://sub.example.com/top.vtt'), true);
  assert.equal(restored.subtitles.has('https://sub.example.com/f9.vtt'), true);

  // Reject siler ve tekrar eklenmesini engeller
  assert.equal(S.velaRejectSubtitle(restored, 'https://sub.example.com/f9.vtt'), true);
  assert.equal(restored.subtitles.has('https://sub.example.com/f9.vtt'), false);
  assert.equal(S.velaUpsertSubtitle(restored, { url: 'https://sub.example.com/f9.vtt', lang: 'de', frame_id: 9 }), null);

  // ClearTabItems hem items hem subtitles temizler
  T.velaClearTabItems(restored);
  assert.equal(restored.subtitles.size, 0);

  // Hassas alan adlari reddedilir
  assert.equal(S.velaUpsertSubtitle(st, { url: 'https://accounts.google.com/s.vtt', lang: 'tr' }), null);
  const sensSt = T.velaNewTabState('https://mail.google.com/mail/u/0/', 'Gmail');
  assert.equal(S.velaUpsertSubtitle(sensSt, { url: 'https://sub.example.com/ok.vtt', lang: 'tr' }), null);
});

test('frame oncelikli secim ve 24 oge tavani uygulanir', () => {
  const st = T.velaNewTabState(PAGE_URL, 'BCS');
  S.velaUpsertSubtitle(st, { url: 'https://sub.example.com/top.vtt', lang: 'en', frame_id: 0, source: 'network' });
  S.velaUpsertSubtitle(st, { url: 'https://sub.example.com/f5.vtt', lang: 'tr', label: 'Türkçe', frame_id: 5, source: 'track' });
  S.velaUpsertSubtitle(st, { url: 'https://sub.example.com/f9.vtt', lang: 'de', frame_id: 9, source: 'track' });

  const itemF5 = { url: 'https://cdn.example.com/index_287.m3u8', owners: [{ frame_id: 5, document_id: 'd5' }] };
  const picked = S.velaSelectSubtitlesForCandidate(st, itemF5);
  assert.deepEqual(picked.map((p) => p.url), [
    'https://sub.example.com/f5.vtt',
    'https://sub.example.com/top.vtt'
  ]);

  // 30 adet altyazi ekle -> en fazla 24 doner
  for (let i = 0; i < 30; i += 1) {
    S.velaUpsertSubtitle(st, { url: `https://sub.example.com/many_${i}.vtt`, lang: 'en', frame_id: 5, source: 'network' });
  }
  assert.equal(S.velaSelectSubtitlesForCandidate(st, itemF5).length, 24);
});

test('background uctan uca: webRequest + page_signal -> popup_enqueue subtitles tasir', async () => {
  const { listeners, nativeMessages } = loadBackground();

  // Video adayi frame 5'te
  listeners.onBeforeSendHeaders({
    tabId: 10,
    frameId: 5,
    documentId: 'doc5',
    type: 'xmlhttprequest',
    url: 'https://cdn.example.com/hls/index_287.m3u8',
    initiator: 'https://embed.example.com',
    requestHeaders: [{ name: 'Referer', value: 'https://embed.example.com/' }]
  });
  listeners.onHeadersReceived({
    tabId: 10,
    frameId: 5,
    documentId: 'doc5',
    statusCode: 200,
    type: 'xmlhttprequest',
    url: 'https://cdn.example.com/hls/index_287.m3u8',
    responseHeaders: [{ name: 'Content-Type', value: 'application/vnd.apple.mpegurl' }]
  });

  // Gercek VTT + 404 VTT + reddedilecek HLS VTT
  for (const subUrl of ['https://sub.example.com/bcs-tr.vtt', 'https://sub.example.com/bad-hls.vtt']) {
    listeners.onBeforeSendHeaders({
      tabId: 10,
      frameId: 5,
      documentId: 'doc5',
      type: 'xmlhttprequest',
      url: subUrl,
      initiator: 'https://embed.example.com',
      requestHeaders: [{ name: 'Referer', value: 'https://embed.example.com/' }]
    });
  }
  listeners.onHeadersReceived({
    tabId: 10,
    frameId: 5,
    documentId: 'doc5',
    statusCode: 200,
    type: 'xmlhttprequest',
    url: 'https://sub.example.com/bcs-tr.vtt',
    responseHeaders: [{ name: 'Content-Type', value: 'text/vtt; charset=utf-8' }]
  });
  listeners.onHeadersReceived({
    tabId: 10,
    frameId: 5,
    documentId: 'doc5',
    statusCode: 404,
    type: 'xmlhttprequest',
    url: 'https://sub.example.com/missing.vtt',
    responseHeaders: [{ name: 'Content-Type', value: 'text/vtt' }]
  });
  listeners.onHeadersReceived({
    tabId: 10,
    frameId: 5,
    documentId: 'doc5',
    statusCode: 200,
    type: 'xmlhttprequest',
    url: 'https://sub.example.com/error.vtt',
    responseHeaders: [{ name: 'Content-Type', value: 'text/html' }]
  });
  listeners.onHeadersReceived({
    tabId: 10,
    frameId: 5,
    documentId: 'doc5',
    statusCode: 200,
    type: 'xmlhttprequest',
    url: 'https://sub.example.com/bad-hls.vtt',
    responseHeaders: [{ name: 'Content-Type', value: 'text/vtt' }]
  });

  // page_signal: bad-hls reddedilir, bcs-tr track ile zenginlestirilir
  listeners.onMessage(
    {
      type: 'vela_page_signal',
      pageUrl: 'https://embed.example.com/tv/60059',
      title: 'Embed',
      payload: { kind: 'subtitle_reject', url: 'https://sub.example.com/bad-hls.vtt' }
    },
    { tab: { id: 10, url: PAGE_URL, title: 'Better Call Saul' }, frameId: 5, documentId: 'doc5' },
    () => {}
  );
  listeners.onMessage(
    {
      type: 'vela_page_signal',
      pageUrl: 'https://embed.example.com/tv/60059',
      title: 'Embed',
      payload: { kind: 'subtitle', url: 'https://sub.example.com/bcs-tr.vtt', lang: 'tr', label: 'Türkçe', format: 'vtt', source: 'track' }
    },
    { tab: { id: 10, url: PAGE_URL, title: 'Better Call Saul' }, frameId: 5, documentId: 'doc5' },
    () => {}
  );

  await new Promise((r) => setTimeout(r, 40));

  await new Promise((resolve) => {
    listeners.onMessage(
      {
        type: 'popup_enqueue',
        tabId: 10,
        url: 'https://cdn.example.com/hls/index_287.m3u8',
        pageUrl: PAGE_URL,
        title: 'Better Call Saul',
        hasInlineManifest: false,
        action: 'preview'
      },
      {},
      resolve
    );
  });

  const enqueueMsg = nativeMessages.find((m) => m.op === 'enqueue_media');
  assert.ok(enqueueMsg);
  assert.equal(enqueueMsg.subtitles.length, 1);
  assert.equal(enqueueMsg.subtitles[0].url, 'https://sub.example.com/bcs-tr.vtt');
  assert.equal(enqueueMsg.subtitles[0].lang, 'tr');
  assert.equal(enqueueMsg.subtitles[0].label, 'Türkçe');
  assert.equal(enqueueMsg.subtitles[0].format, 'vtt');
  assert.deepEqual(
    JSON.parse(JSON.stringify(enqueueMsg.subtitles[0].headers)),
    [['Referer', 'https://embed.example.com/']]
  );
});

test('1 haneli saatli SRT/basliksiz VTT yakalanir ve hassas initiator onHeadersReceived reddedilir', async () => {
  const shortCue = '0:00:01.000 --> 0:00:03.000\nSingle digit hour cue\n';
  const h = loadPageHookWithDom({ fetchBody: shortCue, fetchCt: 'text/plain' });
  await h.sandbox.fetch('https://cdn.example.com/subs/short.srt');
  await tick();
  assert.equal(h.payloadsOf('subtitle').length, 1);
  assert.equal(h.payloadsOf('subtitle')[0].url, 'https://cdn.example.com/subs/short.srt');

  const { ctx, listeners } = loadBackground();
  listeners.onHeadersReceived({
    tabId: 77,
    frameId: 0,
    statusCode: 200,
    type: 'xmlhttprequest',
    url: 'https://cdn.example.com/subs/private.vtt',
    initiator: 'https://mail.google.com',
    responseHeaders: [{ name: 'Content-Type', value: 'text/vtt' }]
  });
  await new Promise((r) => setTimeout(r, 30));
  const subCount = vm.runInContext('ensureTab(77).subtitles.size', ctx);
  assert.equal(subCount, 0);
});
