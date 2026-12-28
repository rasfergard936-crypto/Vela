'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

require('../privacy.js');
require('../filters.js');
const T = require('../tab_items.js');

const HOOK_SOURCE = fs.readFileSync(path.join(__dirname, '..', 'page-hook.js'), 'utf8');
const PAGE_URL = 'https://watch.example.com/player/episode-1';
const BLOB_URL = 'blob:https://watch.example.com/worker-created-blob';
const HLS = '#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nseg-1.ts\n';

const tick = () => new Promise((resolve) => setImmediate(resolve));

function loadPageHook({
  pageUrl = PAGE_URL,
  body = HLS,
  contentType = 'application/vnd.apple.mpegurl',
  contentLength = null,
  fetchImpl = null,
  referrer = '',
  xhrResponseType = '',
  xhrResponse = null,
  xhrText = null,
  streamChunks = null
} = {}) {
  const messages = [];
  let blobSeq = 0;
  let readerCancelled = false;

  class FakeURL extends URL {}
  FakeURL.createObjectURL = () => `blob:${pageUrl}/created-${++blobSeq}`;

  class FakeXHR {
    constructor() {
      this.status = 0;
      this.responseType = xhrResponseType;
      this.responseText = '';
      this.response = null;
      this.responseURL = '';
      this._onLoad = null;
      this._requestUrl = '';
    }
    open(_method, url) { this._requestUrl = url; }
    addEventListener(type, listener) { if (type === 'load') this._onLoad = listener; }
    send() {
      this.status = 200;
      this.responseURL = this._requestUrl;
      if (this.responseType && this.responseType !== 'text') {
        this.response = xhrResponse;
      } else {
        this.responseText = xhrText !== null ? xhrText : body;
      }
      if (this._onLoad) this._onLoad();
    }
  }

  class FakeXMLSerializer {
    serializeToString(node) {
      return node && node.__xml ? node.__xml : '';
    }
  }

  const makeClone = () => {
    if (Array.isArray(streamChunks)) {
      let idx = 0;
      return {
        body: {
          getReader: () => ({
            read: async () => {
              if (idx >= streamChunks.length) return { done: true, value: undefined };
              return { done: false, value: streamChunks[idx++] };
            },
            cancel: async () => { readerCancelled = true; }
          })
        },
        text: async () => body
      };
    }
    return { text: async () => body };
  };

  const sandbox = {
    location: { href: pageUrl },
    document: { referrer, addEventListener() {} },
    postMessage: (message) => messages.push(message),
    URL: FakeURL,
    Blob,
    TextDecoder,
    XMLSerializer: FakeXMLSerializer,
    XMLHttpRequest: FakeXHR,
    fetch: fetchImpl || (async (input) => {
      const url = typeof input === 'string' ? input : input.url;
      return {
        ok: true,
        url,
        headers: {
          get: (name) => {
            const lower = name.toLowerCase();
            if (lower === 'content-type') return contentType;
            if (lower === 'content-length') return contentLength;
            return null;
          }
        },
        clone: makeClone
      };
    })
  };

  vm.createContext(sandbox);
  vm.runInContext('globalThis.window = globalThis;', sandbox);
  vm.runInContext(HOOK_SOURCE, sandbox, { filename: 'page-hook.js' });

  const manifests = () => messages
    .filter((m) => m && m.__velaPageHook && m.payload && m.payload.kind === 'manifest')
    .map((m) => m.payload);
  return { sandbox, manifests, wasReaderCancelled: () => readerCancelled };
}

test('fetch: worker blob (createObjectURL yakalanmadan) icin baseUrl http(s) belge adresidir', async () => {
  const { sandbox, manifests } = loadPageHook();
  await sandbox.fetch(BLOB_URL);
  await tick();

  const payloads = manifests();
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].url, BLOB_URL);
  assert.equal(payloads[0].baseUrl, PAGE_URL);
  assert.match(payloads[0].baseUrl, /^https?:\/\//);
  assert.equal(payloads[0].body, HLS);
});

test('XHR: worker blob (createObjectURL yakalanmadan) icin baseUrl http(s) belge adresidir', async () => {
  const { sandbox, manifests } = loadPageHook();
  const xhr = new sandbox.XMLHttpRequest();
  xhr.open('GET', BLOB_URL);
  xhr.send();
  await tick();

  const payloads = manifests();
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].url, BLOB_URL);
  assert.equal(payloads[0].baseUrl, PAGE_URL);
  assert.match(payloads[0].baseUrl, /^https?:\/\//);
  assert.equal(payloads[0].body, HLS);
});

test('URL.createObjectURL: blob manifest icin baseUrl http(s) belge adresidir', async () => {
  const { sandbox, manifests } = loadPageHook();
  const blob = new Blob([HLS], { type: 'application/vnd.apple.mpegurl' });
  const blobUrl = sandbox.URL.createObjectURL(blob);
  assert.match(blobUrl, /^blob:/);
  await tick();
  await tick();

  const payloads = manifests();
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].url, blobUrl);
  assert.equal(payloads[0].baseUrl, PAGE_URL);
  assert.match(payloads[0].baseUrl, /^https?:\/\//);
});

test('blob olmayan mutlak URL baseUrl olarak kendisini korur (fetch ve XHR)', async () => {
  const masterUrl = 'https://cdn.example.com/hls/master.m3u8';
  const { sandbox, manifests } = loadPageHook();
  await sandbox.fetch(masterUrl);
  const xhr = new sandbox.XMLHttpRequest();
  xhr.open('GET', masterUrl);
  xhr.send();
  await tick();

  const payloads = manifests();
  assert.equal(payloads.length, 2);
  for (const payload of payloads) {
    assert.equal(payload.url, masterUrl);
    assert.equal(payload.baseUrl, masterUrl);
  }
});

test('tab_items: createObjectURL ve ardindan fetch raporu base_url http(s) kalir', async () => {
  const { sandbox, manifests } = loadPageHook();
  const blobUrl = sandbox.URL.createObjectURL(new Blob([HLS], { type: 'application/vnd.apple.mpegurl' }));
  await tick();
  await tick();
  await sandbox.fetch(blobUrl);
  await tick();

  const payloads = manifests();
  assert.equal(payloads.length, 2);

  const st = T.velaNewTabState(PAGE_URL, 'Bölüm 1');
  for (const payload of payloads) {
    T.velaUpsertCandidate(st, {
      url: payload.url,
      base_url: payload.baseUrl,
      page_url: PAGE_URL,
      manifest_body: payload.body,
      frame_id: 0,
      document_id: 'docTop'
    });
  }

  const item = st.items.get(blobUrl);
  assert.ok(item);
  assert.match(item.base_url, /^https?:\/\//);
  assert.equal(item.base_url, PAGE_URL);
});

test('fetch: Content-Type bos olan sahte .txt HLS manifestini (master.txt) yakalar', async () => {
  const fakeExtUrl = 'https://balancehls4.playmix.uno/hls/k/demo/ep.mp4/master.txt?s=tok';
  const { sandbox, manifests } = loadPageHook({ contentType: '' });
  await sandbox.fetch(fakeExtUrl);
  await tick();

  const payloads = manifests();
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].url, fakeExtUrl);
  assert.equal(payloads[0].body, HLS);
});

test('fetch: basarisiz istek orijinal Promisei aynen dondurur ve page-hook kaynakli unhandled rejection uretmez', async () => {
  const networkErr = new TypeError('Failed to fetch');
  const createdPromises = [];
  const { sandbox } = loadPageHook({
    fetchImpl: () => {
      const p = Promise.reject(networkErr);
      createdPromises.push(p);
      return p;
    }
  });

  // 1) Hata yakalayan cagirici orijinal Promise'i ve ayni hatayi alir
  const handled = sandbox.fetch('https://github.com/example/releases');
  assert.strictEqual(handled, createdPromises[0]);
  await assert.rejects(handled, (err) => err === networkErr);

  // 2) Fire-and-forget cagri (sayfa .catch() koymadiginda) page-hook kaynakli unhandledRejection uretmez
  const unhandled = [];
  const onUnhandled = (reason) => unhandled.push(reason);
  process.on('unhandledRejection', onUnhandled);
  try {
    const fireAndForget = sandbox.fetch('https://github.com/example/telemetry');
    assert.strictEqual(fireAndForget, createdPromises[1]);
    await tick();
    await tick();
  } finally {
    process.off('unhandledRejection', onUnhandled);
  }
  assert.deepEqual(unhandled, []);
});

test('fetch: Content-Length gizli CORS image/jpeg ve application/octet-stream manifestini yakalar, gercek PNG akisini hemen iptal eder', async () => {
  const imgUrl = 'https://cdn.example.com/assets/poster.jpg';
  const octetUrl = 'https://cdn.example.com/assets/data.bin';
  const dashBody = '<MPD xmlns="urn:mpeg:dash:schema:mpd:2011"></MPD>';

  const imgHook = loadPageHook({
    contentType: 'image/jpeg',
    contentLength: null,
    streamChunks: [new TextEncoder().encode(HLS)]
  });
  await imgHook.sandbox.fetch(imgUrl);
  await tick();
  await tick();
  assert.equal(imgHook.manifests().length, 1);
  assert.equal(imgHook.manifests()[0].url, imgUrl);
  assert.equal(imgHook.wasReaderCancelled(), false);

  const octetHook = loadPageHook({
    contentType: 'application/octet-stream',
    contentLength: null,
    body: dashBody,
    streamChunks: [new TextEncoder().encode(dashBody)]
  });
  await octetHook.sandbox.fetch(octetUrl);
  await tick();
  await tick();
  assert.equal(octetHook.manifests().length, 1);
  assert.equal(octetHook.manifests()[0].body, dashBody);

  const pngBytes = new Uint8Array([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D]);
  const realPngHook = loadPageHook({
    contentType: 'image/png',
    contentLength: null,
    streamChunks: [pngBytes, new Uint8Array(1024)]
  });
  await realPngHook.sandbox.fetch('https://cdn.example.com/real.png');
  await tick();
  await tick();
  assert.equal(realPngHook.manifests().length, 0);
  assert.equal(realPngHook.wasReaderCancelled(), true);
});

test('XHR: arraybuffer, blob ve XML document (<MPD>) manifestlerini yakalar, ikili PNG arraybufferi yok sayar', async () => {
  const mpd = '<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011"></MPD>';
  const hlsBuf = new TextEncoder().encode(HLS).buffer;
  const abHook = loadPageHook({ xhrResponseType: 'arraybuffer', xhrResponse: hlsBuf });
  const x1 = new abHook.sandbox.XMLHttpRequest();
  x1.open('GET', 'https://cdn.example.com/shaka/master.m3u8');
  x1.send();
  await tick();
  assert.equal(abHook.manifests().length, 1);
  assert.equal(abHook.manifests()[0].body, HLS);

  const pngAb = new Uint8Array([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00]).buffer;
  const pngHook = loadPageHook({ xhrResponseType: 'arraybuffer', xhrResponse: pngAb });
  const x2 = new pngHook.sandbox.XMLHttpRequest();
  x2.open('GET', 'https://cdn.example.com/shaka/thumb.png');
  x2.send();
  await tick();
  assert.equal(pngHook.manifests().length, 0);

  const blobHook = loadPageHook({
    xhrResponseType: 'blob',
    xhrResponse: new Blob([mpd], { type: 'application/dash+xml' })
  });
  const x3 = new blobHook.sandbox.XMLHttpRequest();
  x3.open('GET', 'https://cdn.example.com/shaka/manifest.mpd');
  x3.send();
  await tick();
  await tick();
  assert.equal(blobHook.manifests().length, 1);
  assert.equal(blobHook.manifests()[0].body, mpd);

  const docHook = loadPageHook({
    xhrResponseType: 'document',
    xhrResponse: { documentElement: { tagName: 'MPD' }, __xml: mpd }
  });
  const x4 = new docHook.sandbox.XMLHttpRequest();
  x4.open('GET', 'https://cdn.example.com/shaka/doc.mpd');
  x4.send();
  await tick();
  assert.equal(docHook.manifests().length, 1);
  assert.equal(docHook.manifests()[0].body, mpd);
});

test('about:blank iframe icindeki blob manifest baseUrl olarak document.referrer kullanir', async () => {
  const refUrl = 'https://embed.example.com/p/1';
  const blobUrl = 'blob:https://embed.example.com/iframe-blob';
  const { sandbox, manifests } = loadPageHook({ pageUrl: 'about:blank', referrer: refUrl });
  await sandbox.fetch(blobUrl);
  await tick();
  const payloads = manifests();
  assert.equal(payloads.length, 1);
  assert.equal(payloads[0].url, blobUrl);
  assert.equal(payloads[0].baseUrl, refUrl);
});
