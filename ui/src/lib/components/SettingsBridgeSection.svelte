<script lang="ts">
  import {
    getBridgeStatus,
    openExtensionFolder,
    registerBridgeHost,
    unregisterBridgeHost
  } from '../ipc';
  import type { BridgeStatusDto } from '../types';

  interface Props {
    open: boolean;
  }

  let { open }: Props = $props();

  let status = $state<BridgeStatusDto | null>(null);
  let extensionIdInput = $state('');
  let busy = $state(false);
  let feedback = $state<string | null>(null);
  let bridgeError = $state<string | null>(null);

  $effect(() => {
    if (open) {
      void refreshStatus();
    }
  });

  async function refreshStatus() {
    bridgeError = null;
    try {
      const next = await getBridgeStatus();
      status = next;
      if (!extensionIdInput && next.extension_ids.length > 0) {
        extensionIdInput = next.extension_ids[0];
      }
    } catch (err) {
      bridgeError = String(err);
    }
  }

  async function handleRegister() {
    const clean = extensionIdInput.trim();
    if (!clean || busy) return;
    busy = true;
    bridgeError = null;
    feedback = null;
    try {
      const next = await registerBridgeHost(clean);
      status = next;
      feedback = 'Native Messaging köprüsü Chrome ve Edge için kaydedildi.';
    } catch (err) {
      bridgeError = String(err);
    } finally {
      busy = false;
    }
  }

  async function handleUnregister() {
    if (busy) return;
    busy = true;
    bridgeError = null;
    feedback = null;
    try {
      status = await unregisterBridgeHost();
      feedback = 'Tarayıcı köprü kaydı kaldırıldı.';
    } catch (err) {
      bridgeError = String(err);
    } finally {
      busy = false;
    }
  }

  async function handleOpenExtensionFolder() {
    bridgeError = null;
    try {
      await openExtensionFolder();
    } catch (err) {
      bridgeError = String(err);
    }
  }
</script>

<section class="bridge-panel">
  <div class="bridge-head">
    <div>
      <h3>Tarayıcı Köprüsü</h3>
      <p>Chrome / Edge Native Messaging (sıfır açık port, sıfır eşleştirme anahtarı)</p>
    </div>
    <span class="status-pill" class:ok={status?.registered}>
      {status?.registered ? 'Kayıtlı' : 'Kayıtsız'}
    </span>
  </div>

  <div class="field">
    <label class="field-label" for="ext-id-input">Chrome Uzantı Kimliği (32 karakter [a-p])</label>
    <div class="dir-row">
      <input
        id="ext-id-input"
        class="text-input mono"
        type="text"
        placeholder="örn. abcdefghijklmnopponmlkjihgfedcba"
        bind:value={extensionIdInput}
        disabled={busy}
      />
      <button
        type="button"
        class="btn primary small"
        disabled={busy || !extensionIdInput.trim()}
        onclick={() => void handleRegister()}
      >
        {busy ? 'Kaydediliyor...' : 'Köprüyü Kaydet'}
      </button>
    </div>
  </div>

  <div class="bridge-actions">
    {#if status?.registered}
      <button type="button" class="btn ghost small" disabled={busy} onclick={() => void handleUnregister()}>
        Kaydı Kaldır
      </button>
    {/if}
    {#if status?.extension_dir}
      <button type="button" class="btn ghost small" onclick={() => void handleOpenExtensionFolder()}>
        Eklenti Klasörünü Göster
      </button>
    {/if}
  </div>

  {#if status && !status.bridge_exe_found}
    <p class="bridge-note warn">
      {status.bridge_exe_name} bulunamadı; köprüyü kaydetmeden önce vela-bridge ikilisini derleyin.
    </p>
  {/if}
  {#if feedback}
    <p class="bridge-note ok">{feedback}</p>
  {/if}
  {#if bridgeError}
    <p class="bridge-note err">{bridgeError}</p>
  {/if}
</section>

<style>
  .bridge-panel {
    padding-top: 10px;
    border-top: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .bridge-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 12px;
  }

  .bridge-head h3 {
    margin: 0;
    font-size: 13px;
    font-weight: 600;
  }

  .bridge-head p {
    margin: 2px 0 0;
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .status-pill {
    font-size: 11px;
    font-weight: 600;
    padding: 3px 9px;
    border-radius: 999px;
    background: var(--bg-drawer);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .status-pill.ok {
    background: var(--success-soft);
    color: var(--state-success);
    border-color: rgba(34, 197, 94, 0.35);
  }

  .bridge-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .bridge-note {
    margin: 0;
    font-size: 11.5px;
    user-select: text;
  }

  .bridge-note.ok {
    color: var(--state-success);
  }

  .bridge-note.warn {
    color: var(--state-warning);
  }

  .bridge-note.err {
    color: var(--danger-text);
  }
</style>
