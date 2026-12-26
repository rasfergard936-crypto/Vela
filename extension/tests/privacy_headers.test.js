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
        onHeadersReceived: { addListener: () => {} }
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
