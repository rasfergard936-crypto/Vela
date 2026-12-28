'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

function loadBackground() {
  const listeners = {};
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
        sendNativeMessage: () => {},
        sendMessage: () => Promise.resolve()
      },
      action: {
        setBadgeText: () => Promise.resolve(),
        setBadgeBackgroundColor: () => Promise.resolve()
      },
      tabs: {
        query: async () => [],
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
        onBeforeRequest: { addListener: () => {} },
        onBeforeSendHeaders: { addListener: (fn) => { listeners.onBeforeSendHeaders = fn; } },
        onHeadersReceived: { addListener: (fn) => { listeners.onHeadersReceived = fn; } },
        onErrorOccurred: { addListener: (fn) => { listeners.onErrorOccurred = fn; } }
      },
      scripting: { executeScript: async () => {} }
    }
  };
  const ctx = vm.createContext(sandbox);
  const bgCode = fs.readFileSync(path.join(__dirname, '..', 'background.js'), 'utf8');
  vm.runInContext(bgCode, ctx, { filename: 'background.js' });
  return { ctx, listeners, sessionWrites };
}

test('ordinary XHR never captures Cookie/Authorization/X-* or persists to storage.session', async () => {
  const { ctx, listeners, sessionWrites } = loadBackground();
  listeners.onBeforeSendHeaders({
    tabId: 42,
    frameId: 0,
    type: 'xmlhttprequest',
    url: 'https://api.github.com/user/repos',
    initiator: 'https://github.com',
    requestHeaders: [
      { name: 'Cookie', value: 'user_session=SUPER_SECRET_COOKIE' },
      { name: 'Authorization', value: 'Bearer ghp_SUPER_SECRET_TOKEN' },
      { name: 'X-Custom-Auth', value: 'secret-api-key' },
      { name: 'Referer', value: 'https://github.com/' }
    ]
  });
  await new Promise((r) => setTimeout(r, 30));

  assert.equal(sessionWrites.length, 0);
  const rawStored = vm.runInContext('JSON.stringify(Array.from(ensureTab(42).recentHeaders.entries()))', ctx);
  assert.ok(!rawStored.includes('SUPER_SECRET_COOKIE'));
  assert.ok(!rawStored.includes('ghp_SUPER_SECRET_TOKEN'));
  assert.ok(!rawStored.includes('secret-api-key'));
  assert.ok(rawStored.includes('Referer'));
});

test('media request captures full headers, but velaSerializeTab omits recentHeaders', async () => {
  const { ctx, listeners, sessionWrites } = loadBackground();
  listeners.onBeforeSendHeaders({
    tabId: 7,
    frameId: 0,
    type: 'xmlhttprequest',
    url: 'https://cdn.example.com/hls/master.m3u8',
    initiator: 'https://watch.example.com',
    requestHeaders: [
      { name: 'Cookie', value: 'media_sid=abc' },
      { name: 'Authorization', value: 'Bearer media_tok' },
      { name: 'Referer', value: 'https://watch.example.com/' }
    ]
  });
  await new Promise((r) => setTimeout(r, 30));

  assert.ok(sessionWrites.length >= 1);
  const serialized = sessionWrites[sessionWrites.length - 1].tab_7;
  assert.equal('recentHeaders' in serialized, false);
  const storedItem = serialized.items[0][1];
  const headerNames = storedItem.headers.map((h) => h[0]);
  assert.deepEqual(headerNames.sort(), ['Authorization', 'Cookie', 'Referer']);

  const deserialized = vm.runInContext('velaDeserializeTab({ pageUrl: "", items: [], recentHeaders: [["x", [["Cookie","bad"]]]] })', ctx);
  assert.equal(deserialized.recentHeaders.size, 0);
});

test('sensitive tab pageUrl prevents capturing even non-secret headers', async () => {
  const { ctx, listeners, sessionWrites } = loadBackground();
  vm.runInContext('ensureTab(9).pageUrl = "https://mail.google.com/mail/u/0/"', ctx);
  listeners.onBeforeSendHeaders({
    tabId: 9,
    frameId: 0,
    type: 'xmlhttprequest',
    url: 'https://cdn.example.com/video.mp4',
    requestHeaders: [
      { name: 'Cookie', value: 'gmail_cookie=secret' }
    ]
  });
  await new Promise((r) => setTimeout(r, 30));

  assert.equal(sessionWrites.length, 0);
  const itemCount = vm.runInContext('ensureTab(9).items.size', ctx);
  assert.equal(itemCount, 0);
});

test('buildBoundedCandidates measures UTF-8 byte length rather than UTF-16 code units', () => {
  const { ctx } = loadBackground();
  const res = vm.runInContext(`
    const items = new Map();
    const emojiTitle = '😀'.repeat(210000);
    items.set('https://cdn.example.com/v.mp4', { url: 'https://cdn.example.com/v.mp4', title: emojiTitle });
    buildBoundedCandidates(items).length;
  `, ctx);
  // 210,000 emojis = 420,000 UTF-16 chars (< 800 KiB), but 840,000 UTF-8 bytes (> 800 KiB cap)
  assert.equal(res, 0);
});

test('privacy filter allows id.* and benign *bank* domains while blocking real banks', () => {
  const { ctx } = loadBackground();
  const res = vm.runInContext(`({
    idTwitch: velaIsSensitiveUrl('https://id.twitch.tv/video/1'),
    idWiki: velaIsSensitiveUrl('https://id.wikipedia.org/wiki/Test'),
    softbank: velaIsSensitiveUrl('https://softbank.jp/video'),
    soundbank: velaIsSensitiveUrl('https://soundbank.example.com/a.mp3'),
    mybank: velaIsSensitiveUrl('https://mybank.com/login')
  })`, ctx);
  assert.equal(res.idTwitch, false);
  assert.equal(res.idWiki, false);
  assert.equal(res.softbank, false);
  assert.equal(res.soundbank, false);
  assert.equal(res.mybank, true);
});

test('popup_enqueue ignores calls originating from webpage content scripts (sender.tab set)', () => {
  const { listeners } = loadBackground();
  let responded = false;
  const ret = listeners.onMessage(
    { type: 'popup_enqueue', tabId: 1, url: 'https://cdn.example.com/v.mp4', action: 'download' },
    { tab: { id: 1, url: 'https://evil.example.com/' }, frameId: 0 },
    () => { responded = true; }
  );
  assert.equal(ret, undefined);
  assert.equal(responded, false);
});

test('vela_page_signal stores valid inline manifest body and rejects >192 KiB manifest', async () => {
  const { ctx, listeners } = loadBackground();
  const hls = '#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-STREAM-INF:BANDWIDTH=2000000\nsublist_2.txt\n';
  const masterUrl = 'https://balancehls4.playmix.uno/hls/k/demo/ep.mp4/master.txt?s=tok';
  listeners.onMessage(
    {
      type: 'vela_page_signal',
      pageUrl: 'https://hdfilmcehennemi.is/dizi/demo/',
      title: 'Demo',
      payload: { kind: 'manifest', url: masterUrl, baseUrl: masterUrl, body: hls }
    },
    { tab: { id: 55, url: 'https://hdfilmcehennemi.is/dizi/demo/', title: 'Demo' }, frameId: 0 },
    () => {}
  );
  listeners.onMessage(
    {
      type: 'vela_page_signal',
      pageUrl: 'https://hdfilmcehennemi.is/dizi/demo/',
      title: 'Demo',
      payload: { kind: 'manifest', url: 'https://cdn.example.com/huge.m3u8', baseUrl: 'https://cdn.example.com/huge.m3u8', body: '#EXTM3U\n' + 'A'.repeat(200 * 1024) }
    },
    { tab: { id: 55, url: 'https://hdfilmcehennemi.is/dizi/demo/', title: 'Demo' }, frameId: 0 },
    () => {}
  );
  await new Promise((r) => setTimeout(r, 40));

  const saved = vm.runInContext(`({
    master: ensureTab(55).items.get('${masterUrl}')?.manifest_body || null,
    huge: ensureTab(55).items.has('https://cdn.example.com/huge.m3u8')
  })`, ctx);
  assert.equal(saved.master, hls);
  assert.equal(saved.huge, false);
});

test('extensionless fake manifest promotes ephemeral Cookie on confirmation while json XHR purges it', async () => {
  const { ctx, listeners } = loadBackground();
  const fakeUrl = 'https://cdn.example.com/api/playlist?id=9';
  const jsonUrl = 'https://api.github.com/user/repos';

  listeners.onBeforeSendHeaders({
    requestId: 'req-1',
    tabId: 12,
    frameId: 0,
    type: 'xmlhttprequest',
    url: fakeUrl,
    initiator: 'https://watch.example.com',
    requestHeaders: [
      { name: 'Cookie', value: 'sid=PLAYLIST_COOKIE' },
      { name: 'Referer', value: 'https://watch.example.com/ep/9' }
    ]
  });
  listeners.onBeforeSendHeaders({
    requestId: 'req-2',
    tabId: 12,
    frameId: 0,
    type: 'xmlhttprequest',
    url: jsonUrl,
    initiator: 'https://github.com',
    requestHeaders: [
      { name: 'Cookie', value: 'gh=NEVER_KEEP' },
      { name: 'Referer', value: 'https://github.com/' }
    ]
  });
  listeners.onHeadersReceived({
    requestId: 'req-1',
    tabId: 12,
    frameId: 0,
    statusCode: 200,
    type: 'xmlhttprequest',
    url: fakeUrl,
    responseHeaders: [{ name: 'Content-Type', value: 'text/plain; charset=utf-8' }]
  });
  listeners.onHeadersReceived({
    requestId: 'req-2',
    tabId: 12,
    frameId: 0,
    statusCode: 200,
    type: 'xmlhttprequest',
    url: jsonUrl,
    responseHeaders: [{ name: 'Content-Type', value: 'application/json' }]
  });
  await new Promise((r) => setTimeout(r, 30));

  const recentRaw = vm.runInContext('JSON.stringify(Array.from(ensureTab(12).recentHeaders.entries()))', ctx);
  assert.ok(!recentRaw.includes('PLAYLIST_COOKIE'));
  assert.ok(!recentRaw.includes('NEVER_KEEP'));
  assert.equal(vm.runInContext('pendingXhrByTabUrl.has("12:' + jsonUrl + '")', ctx), false);

  listeners.onMessage(
    {
      type: 'vela_page_signal',
      pageUrl: 'https://watch.example.com/ep/9',
      title: 'Ep 9',
      payload: { kind: 'manifest', url: fakeUrl, baseUrl: fakeUrl, body: '#EXTM3U\n#EXTINF:4,\nseg.ts\n' }
    },
    { tab: { id: 12, url: 'https://watch.example.com/ep/9', title: 'Ep 9' }, frameId: 0 },
    () => {}
  );
  await new Promise((r) => setTimeout(r, 30));

  const itemHdrs = vm.runInContext(`ensureTab(12).items.get('${fakeUrl}')?.headers || []`, ctx);
  const byName = Object.fromEntries(itemHdrs.map(([k, v]) => [k.toLowerCase(), v]));
  assert.equal(byName.cookie, 'sid=PLAYLIST_COOKIE');
  assert.equal(byName.referer, 'https://watch.example.com/ep/9');
});

test('confirmed media MIME on extensionless URL promotes Cookie in onHeadersReceived', async () => {
  const { ctx, listeners } = loadBackground();
  const url = 'https://cdn.example.com/stream/123';

  listeners.onBeforeSendHeaders({
    requestId: 'req-hls',
    tabId: 13,
    frameId: 0,
    type: 'xmlhttprequest',
    url,
    initiator: 'https://watch.example.com',
    requestHeaders: [
      { name: 'Cookie', value: 'token=HLS_SID' },
      { name: 'Origin', value: 'https://watch.example.com' }
    ]
  });
  listeners.onHeadersReceived({
    requestId: 'req-hls',
    tabId: 13,
    frameId: 0,
    statusCode: 200,
    type: 'xmlhttprequest',
    url,
    responseHeaders: [{ name: 'Content-Type', value: 'application/vnd.apple.mpegurl' }]
  });
  await new Promise((r) => setTimeout(r, 30));

  const itemHdrs = vm.runInContext(`ensureTab(13).items.get('${url}')?.headers || []`, ctx);
  const byName = Object.fromEntries(itemHdrs.map(([k, v]) => [k.toLowerCase(), v]));
  assert.equal(byName.cookie, 'token=HLS_SID');
  assert.equal(byName.origin, 'https://watch.example.com');
});

test('buildBoundedCandidates prioritizes newest capture_seq and strips secret headers', () => {
  const { ctx } = loadBackground();
  const result = vm.runInContext(`
    const items = new Map();
    const bigBody = '#EXTM3U\\n' + 'A'.repeat(180 * 1024);
    for (let i = 1; i <= 5; i++) {
      items.set('https://cdn.example.com/m' + i + '.m3u8', {
        url: 'https://cdn.example.com/m' + i + '.m3u8',
        capture_seq: i,
        manifest_body: bigBody,
        headers: [
          ['Referer', 'https://watch.example.com/'],
          ['Cookie', 'secret=' + i],
          ['Authorization', 'Bearer tok-' + i],
          ['X-Secret', 'x-' + i]
        ]
      });
    }
    const packed = buildBoundedCandidates(items);
    ({
      seqs: packed.map((x) => x.capture_seq),
      headerNames: packed[0].headers.map(([k]) => k),
      origCookieStillIntact: items.get('https://cdn.example.com/m5.m3u8').headers.some(([k]) => k === 'Cookie')
    });
  `, ctx);

  assert.equal(result.seqs[0], 5);
  assert.ok(result.seqs.includes(4));
  assert.ok(!result.seqs.includes(1));
  assert.deepEqual(Array.from(result.headerNames), ['Referer']);
  assert.equal(result.origCookieStillIntact, true);
});

test('buildBoundedEnqueueMessage enforces under 960 KiB UTF-8 budget', () => {
  const { ctx } = loadBackground();
  const res = vm.runInContext(`
    const subs = [];
    for (let i = 0; i < 24; i++) {
      subs.push({
        url: 'https://cdn.example.com/sub/' + i + '.vtt',
        headers: [['Cookie', 'C'.repeat(45 * 1024)]]
      });
    }
    const msg = buildBoundedEnqueueMessage({
      op: 'enqueue_media',
      source_url: 'https://cdn.example.com/master.m3u8',
      manifest_body: '#EXTM3U\\n' + 'M'.repeat(180 * 1024),
      headers: [['Referer', 'https://watch.example.com/']],
      subtitles: subs
    });
    const bytes = UTF8_ENCODER.encode(JSON.stringify(msg)).length;
    ({ bytes, subCount: msg.subtitles.length });
  `, ctx);

  assert.ok(res.bytes <= 960 * 1024, `expected <= 960 KiB, got ${res.bytes}`);
  assert.ok(res.subCount >= 1);
});

test('navKey preserves seek/tracking params changes while clearing on video id change', () => {
  const { ctx } = loadBackground();
  const res = vm.runInContext(`({
    sameSeek: navKey('https://watch.example.com/watch?v=abc&t=10') === navKey('https://watch.example.com/watch?v=abc&t=120&utm_source=x#top'),
    diffVideo: navKey('https://watch.example.com/watch?v=abc&t=10') === navKey('https://watch.example.com/watch?v=xyz&t=10')
  })`, ctx);
  assert.equal(res.sameSeek, true);
  assert.equal(res.diffVideo, false);
});

test('filters.js ignores CMAF/DASH fragment mp4 stems while keeping real videos', () => {
  const { ctx } = loadBackground();
  const res = vm.runInContext(`({
    init: velaIsNoiseUrl('https://cdn.example.com/dash/init.mp4'),
    initAudio: velaIsNoiseUrl('https://cdn.example.com/dash/init-stream1.m4a'),
    seg: velaIsNoiseUrl('https://cdn.example.com/dash/seg-1.mp4?tok=x'),
    chunk: velaIsNoiseUrl('https://cdn.example.com/dash/chunk_042.m4a'),
    frag: velaIsNoiseUrl('https://cdn.example.com/dash/frag-3.mp4'),
    dune: velaIsNoiseUrl('https://cdn.example.com/movies/Dune-Part-1.mp4'),
    episode: velaIsNoiseUrl('https://cdn.example.com/series/episode-1.mp4'),
    movie: velaIsNoiseUrl('https://cdn.example.com/movies/movie.mp4')
  })`, ctx);
  assert.equal(res.init, true);
  assert.equal(res.initAudio, true);
  assert.equal(res.seg, true);
  assert.equal(res.chunk, true);
  assert.equal(res.frag, true);
  assert.equal(res.dune, false);
  assert.equal(res.episode, false);
  assert.equal(res.movie, false);
});

test('vela_page_signal rejects private/local URLs and cross-origin blob/baseUrl forgery', async () => {
  const { ctx, listeners } = loadBackground();
  const send = (payload, pageUrl = 'https://watch.example.com/ep/1') => {
    listeners.onMessage(
      { type: 'vela_page_signal', pageUrl, title: 'Ep 1', payload },
      { tab: { id: 88, url: pageUrl, title: 'Ep 1' }, frameId: 0 },
      () => {}
    );
  };
  const hls = '#EXTM3U\n#EXTINF:4,\nseg.ts\n';

  send({ kind: 'manifest', url: 'http://127.0.0.1:8080/m.m3u8', baseUrl: 'http://127.0.0.1:8080/m.m3u8', body: hls });
  send({ kind: 'manifest', url: 'http://localhost/m.m3u8', baseUrl: 'http://localhost/m.m3u8', body: hls });
  send({ kind: 'manifest', url: 'http://192.168.1.1/m.m3u8', baseUrl: 'http://192.168.1.1/m.m3u8', body: hls });
  send({ kind: 'manifest', url: 'blob:https://evil.other.com/abc', baseUrl: 'https://watch.example.com/ep/1', body: hls });
  send({ kind: 'manifest', url: 'https://cdn-a.example.com/m.m3u8', baseUrl: 'https://evil-b.example.com/other', body: hls });
  send({ kind: 'subtitle', url: 'http://169.254.169.254/latest/meta-data/', format: 'vtt', source: 'network' });
  await new Promise((r) => setTimeout(r, 40));

  const counts = vm.runInContext('({ items: ensureTab(88).items.size, subs: ensureTab(88).subtitles.size })', ctx);
  assert.equal(counts.items, 0);
  assert.equal(counts.subs, 0);
});
