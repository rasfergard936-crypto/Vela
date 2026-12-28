'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const REPO_ROOT = path.resolve(__dirname, '..', '..');
const JS_PRIVACY_PATH = path.join(REPO_ROOT, 'extension', 'privacy.js');
const RS_PRIVACY_PATH = path.join(REPO_ROOT, 'crates', 'vela-core', 'src', 'bridge', 'privacy.rs');

function extractJsList(src, constName) {
  const re = new RegExp(`const\\s+${constName}\\s*=\\s*new\\s+Set\\(\\[([\\s\\S]*?)\\]\\);`);
  const match = src.match(re);
  assert.ok(match, `missing JS constant ${constName}`);
  const items = [];
  for (const m of match[1].matchAll(/'([^']+)'/g)) {
    items.push(m[1]);
  }
  return items;
}

function extractRustList(src, constName) {
  const re = new RegExp(`const\\s+${constName}\\s*:\\s*&\\[&str\\]\\s*=\\s*&\\[([\\s\\S]*?)\\];`);
  const match = src.match(re);
  assert.ok(match, `missing Rust constant ${constName}`);
  const items = [];
  for (const m of match[1].matchAll(/"([^"]+)"/g)) {
    items.push(m[1]);
  }
  return items;
}

test('extension/privacy.js and vela-core privacy.rs domain/label lists stay in 1:1 parity', () => {
  const jsSrc = fs.readFileSync(JS_PRIVACY_PATH, 'utf8');
  const rsSrc = fs.readFileSync(RS_PRIVACY_PATH, 'utf8');

  const pairs = [
    ['EXACT_HOSTS', 'SENSITIVE_EXACT_HOSTS'],
    ['FIRST_LABELS', 'SENSITIVE_FIRST_LABELS'],
    ['BENIGN_BANK_LABELS', 'BENIGN_BANK_LABELS']
  ];

  for (const [jsName, rsName] of pairs) {
    const jsItems = extractJsList(jsSrc, jsName).sort();
    const rsItems = extractRustList(rsSrc, rsName).sort();
    assert.deepEqual(
      jsItems,
      rsItems,
      `JS ${jsName} and Rust ${rsName} diverged!`
    );
  }
});
