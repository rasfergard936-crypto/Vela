<script lang="ts">
  import { engineKindLabel, formatProfileLabel, formatTimestamp } from '../format';
  import type { EngineKind, FormatProfile } from '../types';

  interface Props {
    engineKind: EngineKind;
    formatProfile: FormatProfile;
    videoDone?: number;
    videoTotal?: number;
    audioDone?: number;
    audioTotal?: number;
    rateLimitHits?: number;
    targetPath: string;
    sourceUrl: string;
    errorMessage?: string | null;
    updatedAt?: number | null;
  }

  let {
    engineKind,
    formatProfile,
    videoDone = 0,
    videoTotal = 0,
    audioDone = 0,
    audioTotal = 0,
    rateLimitHits = 0,
    targetPath,
    sourceUrl,
    errorMessage = null,
    updatedAt = null
  }: Props = $props();

  const segmentLabel = $derived.by(() => {
    if (videoTotal > 0 || audioTotal > 0) {
      const parts: string[] = [];
      if (videoTotal > 0) parts.push(`Video ${videoDone}/${videoTotal}`);
      if (audioTotal > 0) parts.push(`Ses ${audioDone}/${audioTotal}`);
      return parts.join(' · ');
    }
    return engineKind === 'native_direct' ? 'Çok parçalı Range / Tek akış' : '—';
  });
</script>

<div class="drawer">
  <div class="grid">
    <div class="kv">
      <span class="k">Motor / Akış</span>
      <span class="v mono">{engineKindLabel(engineKind)} · {formatProfileLabel(formatProfile)}</span>
    </div>

    <div class="kv">
      <span class="k">Segment / Parça</span>
      <span class="v mono tabular">{segmentLabel}</span>
    </div>

    <div class="kv">
      <span class="k">429 Hız Sınırı</span>
      <span class="v mono tabular" class:warn={rateLimitHits > 0}>{rateLimitHits} kez</span>
    </div>

    {#if updatedAt}
      <div class="kv">
        <span class="k">Son Güncelleme</span>
        <span class="v mono tabular">{formatTimestamp(updatedAt)}</span>
      </div>
    {/if}

    <div class="kv span-2">
      <span class="k">İndirme Yolu</span>
      <span class="v mono selectable">{targetPath || '—'}</span>
    </div>

    {#if sourceUrl}
      <div class="kv span-2">
        <span class="k">Kaynak URL</span>
        <span class="v mono selectable">{sourceUrl}</span>
      </div>
    {/if}
  </div>

  {#if errorMessage}
    <div class="err-box mono selectable">
      <strong>Hata Detayı:</strong> {errorMessage}
    </div>
  {/if}
</div>

<style>
  .drawer {
    margin-top: 10px;
    padding: 11px 12px;
    border-radius: 8px;
    background: var(--bg-drawer);
    border: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 8px 14px;
  }

  .kv {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .span-2 {
    grid-column: span 2;
  }

  .k {
    font-size: 10.5px;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--text-muted);
  }

  .v {
    font-size: 11.5px;
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .v.warn {
    color: var(--state-warning);
    font-weight: 600;
  }

  .selectable {
    user-select: text;
    white-space: normal;
    word-break: break-all;
  }

  .err-box {
    padding: 7px 9px;
    border-radius: 6px;
    background: var(--danger-soft);
    border: 1px solid rgba(244, 63, 94, 0.25);
    color: var(--danger-text);
    font-size: 11.5px;
  }
</style>
