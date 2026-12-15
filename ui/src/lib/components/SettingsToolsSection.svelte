<script lang="ts">
  import type { YtdlpUpdateProgressDto, YtdlpUpdateResultDto } from '../types';

  interface Props {
    ytdlpReady: boolean;
    updatingYtdlp: boolean;
    ytdlpProgress: YtdlpUpdateProgressDto | null;
    ytdlpResult: YtdlpUpdateResultDto | null;
    ytdlpError: string | null;
    onUpdateYtdlp: () => Promise<void>;
    onOpenLogs: () => Promise<void>;
  }

  let {
    ytdlpReady,
    updatingYtdlp,
    ytdlpProgress,
    ytdlpResult,
    ytdlpError,
    onUpdateYtdlp,
    onOpenLogs
  }: Props = $props();
</script>

<div class="tools-panel">
  <div class="tools-actions">
    <button
      type="button"
      class="btn ghost small"
      disabled={!ytdlpReady || updatingYtdlp}
      onclick={() => void onUpdateYtdlp()}
    >
      {updatingYtdlp ? 'Güncelleniyor...' : 'yt-dlp Güncelle (-U)'}
    </button>
    <button type="button" class="btn ghost small" onclick={() => void onOpenLogs()}>
      Log Klasörünü Aç
    </button>
  </div>

  {#if ytdlpProgress && updatingYtdlp}
    <p class="tool-note mono">{ytdlpProgress.message}</p>
  {:else if ytdlpResult}
    <p class="tool-note ok mono">{ytdlpResult.summary}</p>
  {/if}
  {#if ytdlpError}
    <p class="tool-note err mono">{ytdlpError}</p>
  {/if}
</div>

<style>
  .tools-panel {
    padding-top: 10px;
    border-top: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .tools-actions {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .tool-note {
    margin: 0;
    font-size: 11.5px;
    color: var(--text-secondary);
    user-select: text;
  }

  .tool-note.ok {
    color: var(--state-success);
  }

  .tool-note.err {
    color: var(--danger-text);
  }
</style>
