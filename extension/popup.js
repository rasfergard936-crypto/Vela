'use strict';

const $ = (id) => document.getElementById(id);

function showFeedback(text, kind) {
  const box = $('feedback-box');
  box.textContent = text;
  box.className = `notice ${kind}`;
}

async function enqueue(tabId, payload, btn) {
  btn.disabled = true;
  const res = await chrome.runtime.sendMessage({ type: 'popup_enqueue', tabId, ...payload });
  btn.disabled = false;
  if (!res || res.op === 'error') {
    showFeedback(res?.message || 'Vela köprüsü ile iletişim kurulamadı.', 'err');
    return;
  }
  if (res.is_drm) {
    showFeedback(`DRM Korumalı: ${res.drm_reason || 'Akış şifreli olduğu için indirilemez.'}`, 'err');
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

  for (const item of state.candidates) {
    const li = document.createElement('li');
    li.className = 'stream-item';

    const top = document.createElement('div');
    top.className = 'stream-top';
    const title = document.createElement('span');
    title.className = 'stream-title truncate';
    title.textContent = item.title;
    top.appendChild(title);

    if (item.is_drm) {
      const drm = document.createElement('span');
      drm.className = 'drm-tag';
      drm.textContent = 'DRM Korumalı';
      top.appendChild(drm);
    }

    const sub = document.createElement('div');
    sub.className = 'stream-sub tabular';
    sub.textContent = item.is_drm && item.drm_reason ? `${item.summary} · ${item.drm_reason}` : item.summary;

    const actions = document.createElement('div');
    actions.className = 'stream-actions';

    const previewBtn = document.createElement('button');
    previewBtn.type = 'button';
    previewBtn.className = 'btn ghost small';
    previewBtn.textContent = "Vela'ya Gönder";
    previewBtn.disabled = !state.hostConnected;
    previewBtn.onclick = () => enqueue(tabId, {
      url: item.url,
      baseUrl: item.resolved_base_url,
      pageUrl: state.pageUrl,
      title: item.title,
      emeDetected: item.is_drm,
      action: 'preview'
    }, previewBtn);

    const dlBtn = document.createElement('button');
    dlBtn.type = 'button';
    dlBtn.className = 'btn primary small';
    dlBtn.textContent = item.is_drm ? 'DRM Korumalı' : 'İndir';
    dlBtn.disabled = !state.hostConnected || item.is_drm;
    dlBtn.onclick = () => enqueue(tabId, {
      url: item.url,
      baseUrl: item.resolved_base_url,
      pageUrl: state.pageUrl,
      title: item.title,
      emeDetected: item.is_drm,
      action: 'download'
    }, dlBtn);

    actions.append(previewBtn, dlBtn);
    li.append(top, sub, actions);
    list.appendChild(li);
  }
}

document.addEventListener('DOMContentLoaded', async () => {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  const state = await chrome.runtime.sendMessage({ type: 'popup_get_state' });
  const pill = $('host-pill');
  pill.textContent = state.hostConnected ? 'Bağlı' : 'Kayıtsız';
  pill.className = `pill ${state.hostConnected ? 'ok' : 'err'}`;

  $('ext-id').textContent = state.extensionId || '';
  $('setup-box').classList.toggle('hidden', state.hostConnected);
  $('copy-id-btn').onclick = async () => {
    await navigator.clipboard.writeText(state.extensionId || '');
    $('copy-id-btn').textContent = 'Kopyalandı';
  };

  if (state.sensitive) {
    $('privacy-box').classList.remove('hidden');
    $('main-area').classList.add('hidden');
    return;
  }

  $('page-title').textContent = state.pageTitle || 'Aktif Sekme';
  $('page-url').textContent = state.pageUrl || '';
  const pageBtn = $('send-page-btn');
  pageBtn.disabled = !state.hostConnected || !state.pageUrl;
  pageBtn.onclick = () => enqueue(tab.id, {
    url: state.pageUrl,
    pageUrl: state.pageUrl,
    title: state.pageTitle,
    emeDetected: state.emeDetected,
    action: 'preview'
  }, pageBtn);

  renderCandidates(tab.id, state);
});
