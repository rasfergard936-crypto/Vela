<script lang="ts">
  import type { BridgeDrmWarningDto, FormatProfile } from '../types';

  interface Props {
    urlInput: string;
    formatProfile: FormatProfile;
    resolving: boolean;
    errorMsg: string | null;
    drmWarning?: BridgeDrmWarningDto | null;
    onUrlChange: (val: string) => void;
    onFormatChange: (profile: FormatProfile) => void;
    onResolve: (overrideUrl?: string) => void;
    onDismissError: () => void;
    onDismissDrm?: () => void;
  }

  let {
    urlInput,
    formatProfile,
    resolving,
    errorMsg,
    drmWarning = null,
    onUrlChange,
    onFormatChange,
    onResolve,
    onDismissError,
    onDismissDrm
  }: Props = $props();

  function handleSubmit(e: SubmitEvent) {
    e.preventDefault();
    onResolve();
  }

  function handlePaste(e: ClipboardEvent) {
    const pasted = e.clipboardData?.getData('text/plain')?.trim() ?? '';
    if (/^https?:\/\/\S+$/i.test(pasted)) {
      e.preventDefault();
      onUrlChange(pasted);
      onResolve(pasted);
    }
  }

  function handleFormatSelect(e: Event) {
    const val = (e.currentTarget as HTMLSelectElement).value as FormatProfile;
    onFormatChange(val);
  }
</script>

<header class="omnibar-wrap">
  <form class="omnibar" onsubmit={handleSubmit}>
    <input
      type="url"
      placeholder="Video veya .m3u8 / .mpd / .mp4 URL'si yapıştırın..."
      value={urlInput}
      oninput={(e) => onUrlChange((e.currentTarget as HTMLInputElement).value)}
      onpaste={handlePaste}
      disabled={resolving}
      aria-label="Medya bağlantısı"
    />

    <select
      class="profile-select"
      value={formatProfile}
      onchange={handleFormatSelect}
      disabled={resolving}
      aria-label="Format profili"
    >
      <option value="mp4_universal">MP4 (Evrensel)</option>
      <option value="mkv_original">MKV (Orijinal)</option>
      <option value="audio_m4a">Ses (M4A)</option>
      <option value="audio_mp3">Ses (MP3)</option>
    </select>

    <button class="btn primary" type="submit" disabled={resolving || !urlInput.trim()}>
      {resolving ? 'Çözümleniyor...' : 'Çözümle'}
    </button>
  </form>

  {#if drmWarning}
    <div class="banner-drm" role="alert">
      <span class="drm-badge">DRM Korumalı</span>
      <span class="drm-text"><strong>{drmWarning.title}</strong> — {drmWarning.reason}</span>
      <button type="button" class="icon-btn" onclick={() => onDismissDrm?.()} aria-label="Kapat">✕</button>
    </div>
  {/if}

  {#if errorMsg}
    <div class="banner-error" role="alert">
      <span>{errorMsg}</span>
      <button type="button" class="icon-btn" onclick={onDismissError} aria-label="Kapat">✕</button>
    </div>
  {/if}
</header>

<style>
  .omnibar-wrap {
    background: var(--bg-sidebar);
    border-bottom: 1px solid var(--border-subtle);
    padding: 14px 22px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .omnibar {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .omnibar input {
    flex: 1;
    min-width: 0;
    background: var(--bg-input);
    color: var(--text-primary);
    border: 1px solid var(--border-subtle);
    border-radius: 8px;
    padding: 9px 12px;
    font-size: 13px;
    outline: none;
  }

  .omnibar input:focus,
  .profile-select:focus {
    border-color: var(--accent);
  }

  .profile-select {
    background: var(--bg-card);
    color: var(--text-primary);
    border: 1px solid var(--border-subtle);
    border-radius: 8px;
    padding: 9px 10px;
    font-size: 12.5px;
    outline: none;
  }

  .banner-drm {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px 12px;
    border-radius: 8px;
    background: var(--danger-soft);
    border: 1px solid rgba(244, 63, 94, 0.35);
    color: var(--danger-text);
    font-size: 12.5px;
  }

  .drm-badge {
    padding: 2px 7px;
    border-radius: 999px;
    background: var(--state-danger);
    color: #ffffff;
    font-size: 11px;
    font-weight: 700;
    flex-shrink: 0;
  }

  .drm-text {
    flex: 1;
    min-width: 0;
  }
</style>
