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

function loadPageHook({ pageUrl = PAGE_URL, body = HLS, contentType = 'application/vnd.apple.mpegurl' } = {}) {
  const messages = [];
  let blobSeq = 0;

  class FakeURL extends URL {}
  FakeURL.createObjectURL = () => `blob:${pageUrl}/created-${++blobSeq}`;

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
      this.responseText = body;
      if (this._onLoad) this._onLoad();
    }
  }

  const sandbox = {
    location: { href: pageUrl },
    document: { addEventListener() {} },
    postMessage: (message) => messages.push(message),
    URL: FakeURL,
    Blob,
    XMLHttpRequest: FakeXHR,
    fetch: async (input) => {
      const url = typeof input === 'string' ? input : input.url;
      return {
        ok: true,
        url,
        headers: {
          get: (name) => (name.toLowerCase() === 'content-type' ? contentType : null)
        },
        clone: () => ({ text: async () => body })
      };
    }
  };

  vm.createContext(sandbox);
  vm.runInContext('globalThis.window = globalThis;', sandbox);
  vm.runInContext(HOOK_SOURCE, sandbox, { filename: 'page-hook.js' });

  const manifests = () => messages
    .filter((m) => m && m.__velaPageHook && m.payload && m.payload.kind === 'manifest')
    .map((m) => m.payload);
  return { sandbox, manifests };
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
