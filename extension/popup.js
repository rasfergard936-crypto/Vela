'use strict';

const $ = (id) => document.getElementById(id);

let currentTabId = null;
let lastExtensionId = '';
let refreshTimer = null;
let refreshInFlight = false;
let refreshQueued = false;
const requestTracker = velaCreateActionRequestTracker();

function showFeedback(text, kind) {
  const box = $('feedback-box');
  box.textContent = text;
  box.className = `notice ${kind}`;
}

async function enqueue(tabId, payload, btn) {
  btn.disabled = true;
  const actionKey = `${tabId ?? ''}:${payload.action || 'preview'}:${payload.url || ''}`;
  const requestId = requestTracker.nextRequestId(actionKey);
  const res = await chrome.runtime.sendMessage({
    type: 'popup_enqueue',
    tabId,
    requestId,
    ...payload
  });
  requestTracker.recordResult(actionKey, requestId, res);
  btn.disabled = false;
  if (!res || res.op === 'error') {
    showFeedback(res?.message || 'Vela köprüsü ile iletişim kurulamadı.', 'err');
    return;
  }
  if (res.is_drm) {
    showFeedback(`DRM Korumalı: ${res.drm_reason || 'Akış şifreli olduğu için indirilemez.'}`, 'err');
    return;
  }
  if (res.vela_launched === false) {
    showFeedback("Akış Vela'ya kaydedildi ancak uygulama otomatik açılamadı. Vela'yı elle açın.", 'err');
    return;
  }
  showFeedback(
    res.action === 'download' ? "İndirme Vela'da başlatıldı." : "Medya Vela'da Hazır listesine eklendi.",
    'ok'
  );
}

function renderCandidates(tabId, state) {
  const list = $('stream-list');
  list.replaceChildren();
  $('stream-count').textContent = String(state.candidates.length);
  $('empty-note').classList.toggle('hidden', state.candidates.length > 0);
  const latestSeq = state.candidates.reduce((m, c) => Math.max(m, c.capture_seq || 0), 0);

  state.candidates.forEach((item, idx) => {
    const li = document.createElement('li');
    li.className = 'stream-item';

    const top = document.createElement('div');
    top.className = 'stream-top';
    const title = document.createElement('span');
    title.className = 'stream-title truncate';
    title.textContent = item.title;
    top.appendChild(title);

    if (idx === 0 && state.candidates.length > 1 && (item.capture_seq || 0) > 0 && item.capture_seq === latestSeq) {
      const latest = document.createElement('span');
      latest.className = 'latest-tag';
      latest.textContent = 'Son';
      top.appendChild(latest);
    }

    if (item.is_drm) {
      const drm = document.createElement('span');
      drm.className = 'drm-tag';
      drm.textContent = 'DRM Korumalı';
      top.appendChild(drm);
    }

    const sub = document.createElement('div');
    sub.className = 'stream-sub tabular';
    sub.textContent = item.is_drm && item.drm_reason ? `${item.summary} · ${item.drm_reason}` : item.summary;

    const hint = item.source_hint ? document.createElement('div') : null;
    if (hint) {
      hint.className = 'stream-hint truncate mono';
      hint.textContent = item.source_hint;
      hint.title = item.source_hint;
    }

    const actions = document.createElement('div');
    actions.className = 'stream-actions';

    const basePayload = {
      url: item.url,
      baseUrl: item.resolved_base_url,
      pageUrl: state.pageUrl,
      title: item.title,
      emeDetected: item.is_drm,
      hasInlineManifest: Boolean(item.has_inline_manifest)
    };

    const previewBtn = document.createElement('button');
    previewBtn.type = 'button';
    previewBtn.className = 'btn ghost small';
    previewBtn.textContent = "Vela'ya Gönder";
    previewBtn.disabled = !state.hostConnected;
    previewBtn.onclick = () => enqueue(tabId, { ...basePayload, action: 'preview' }, previewBtn);

    const dlBtn = document.createElement('button');
    dlBtn.type = 'button';
    dlBtn.className = 'btn primary small';
    dlBtn.textContent = item.is_drm ? 'DRM Korumalı' : 'İndir';
    dlBtn.disabled = !state.hostConnected || item.is_drm;
    dlBtn.onclick = () => enqueue(tabId, { ...basePayload, action: 'download' }, dlBtn);

    actions.append(previewBtn, dlBtn);
    li.append(top, sub, ...(hint ? [hint] : []), actions);
    list.appendChild(li);
  });
}

function applyState(state) {
  if (typeof state.tabId === 'number') {
    currentTabId = state.tabId;
  }
  lastExtensionId = state.extensionId || '';

  const pill = $('host-pill');
  pill.textContent = state.hostConnected ? 'Bağlı' : 'Kayıtsız';
  pill.className = `pill ${state.hostConnected ? 'ok' : 'err'}`;

  $('ext-id').textContent = lastExtensionId;
  $('setup-box').classList.toggle('hidden', state.hostConnected);

  $('privacy-box').classList.toggle('hidden', !state.sensitive);
  $('main-area').classList.toggle('hidden', Boolean(state.sensitive));
  if (state.sensitive) return;

  $('page-title').textContent = state.pageTitle || 'Aktif Sekme';
  $('page-url').textContent = state.pageUrl || '';
  const pageBtn = $('send-page-btn');
  pageBtn.disabled = !state.hostConnected || !state.pageUrl;
  pageBtn.onclick = () => enqueue(currentTabId, {
    url: state.pageUrl,
    pageUrl: state.pageUrl,
    title: state.pageTitle,
    emeDetected: state.emeDetected,
    action: 'preview'
  }, pageBtn);

  renderCandidates(currentTabId, state);
}

async function refreshState() {
  if (refreshInFlight) {
    refreshQueued = true;
    return;
  }
  refreshInFlight = true;
  try {
    do {
      refreshQueued = false;
      const state = await chrome.runtime.sendMessage({ type: 'popup_get_state' });
      if (state) applyState(state);
    } while (refreshQueued);
  } finally {
    refreshInFlight = false;
  }
}

function scheduleRefresh() {
  if (refreshTimer !== null) clearTimeout(refreshTimer);
  refreshTimer = setTimeout(() => {
    refreshTimer = null;
    refreshState();
  }, 150);
}

chrome.runtime.onMessage.addListener((msg) => {
  if (msg?.type !== 'vela_tab_updated') return;
  if (currentTabId === null || msg.tabId === currentTabId) {
    scheduleRefresh();
  }
});

document.addEventListener('DOMContentLoaded', async () => {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  currentTabId = tab?.id ?? null;

  $('copy-id-btn').onclick = async () => {
    await navigator.clipboard.writeText(lastExtensionId);
    $('copy-id-btn').textContent = 'Kopyalandı';
  };

  $('clear-btn').onclick = async () => {
    if (currentTabId === null) return;
    const btn = $('clear-btn');
    btn.disabled = true;
    await chrome.runtime.sendMessage({ type: 'popup_clear_tab', tabId: currentTabId }).catch(() => null);
    btn.disabled = false;
    await refreshState();
  };

  await refreshState();
});
