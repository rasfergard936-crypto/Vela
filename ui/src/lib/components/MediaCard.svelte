<script lang="ts">
  import {
    formatBytes,
    formatBytesProgress,
    formatEta,
    formatProfileShort,
    formatSpeed,
    isActiveState,
    stateLabel
  } from '../format';
  import type { JobView } from '../types';
  import DetailDrawer from './DetailDrawer.svelte';
  import InlineTitle from './InlineTitle.svelte';
  import MediaThumbnail from './MediaThumbnail.svelte';

  interface Props {
    job: JobView;
    onPause: (jobId: string) => void;
    onResume: (jobId: string) => void;
    onCancel: (jobId: string) => void;
    onDelete: (jobId: string) => void;
    onShowFolder: (path: string | null) => void;
    onRename: (jobId: string, newTitle: string) => Promise<void>;
  }

  let { job, onPause, onResume, onCancel, onDelete, onShowFolder, onRename }: Props = $props();
  let expanded = $state(false);

  const active = $derived(isActiveState(job.state));
  const downloading = $derived(job.state === 'downloading' || job.state === 'rate_limited');
  const sizeText = $derived(
    job.state === 'completed'
      ? formatBytes(job.downloaded_bytes)
      : formatBytesProgress(job.downloaded_bytes, job.total_bytes_est)
  );
  const qualityText = $derived(
    job.summary ? job.summary.split('·')[0].trim() : ''
  );
  const etaText = $derived(downloading ? formatEta(job.eta_secs) : null);
</script>

<article class="card">
  <div class="card-main">
    <button
      type="button"
      class="thumb-toggle"
      onclick={() => (expanded = !expanded)}
      aria-expanded={expanded}
      aria-label="Teknik detayları aç veya kapat"
    >
      <MediaThumbnail
        thumbnailUrl={job.thumbnail_url}
        durationSec={job.duration_sec}
        alt={job.title}
      />
    </button>

    <div class="center">
      <div class="title-row">
        <InlineTitle
          title={job.title}
          editable={!active && !job.delivery_pending}
          onCommit={(nextTitle) => onRename(job.id, nextTitle)}
        />
        <span class="state-chip {job.state}">{stateLabel(job.state)}</span>
      </div>

      <button
        type="button"
        class="meta-toggle tabular"
        onclick={() => (expanded = !expanded)}
        aria-expanded={expanded}
      >
        {#if qualityText}
          <span>{qualityText}</span>
          <span>·</span>
        {/if}
        <span>{formatProfileShort(job.format_profile)}</span>
        <span>·</span>
        <span>{sizeText}</span>
        {#if downloading}
          <span>·</span>
          <span>{formatSpeed(job.speed_bps)}</span>
          {#if etaText}
            <span>·</span>
            <span>{etaText}</span>
          {/if}
        {/if}
        <span class="chev">{expanded ? '▴' : '▾'}</span>
      </button>

      {#if active || job.state === 'paused'}
        <div class="progress-row">
          <div class="track">
            <div
              class="fill"
              class:active={downloading}
              class:paused={job.state === 'paused'}
              class:process={job.state === 'muxing' || job.state === 'verifying'}
              style="width: {Math.min(100, Math.max(0, job.percent))}%"
            ></div>
          </div>
          <span class="pct tabular">%{job.percent.toFixed(1)}</span>
        </div>
      {/if}
    </div>

    <div class="actions">
      {#if job.delivery_pending && job.state === 'failed'}
        <button type="button" class="btn ghost small" onclick={() => onShowFolder(job.output_dir)}>
          Klasörü Aç
        </button>
        {#if job.delivery_review}
          <button
            type="button"
            class="icon-btn"
            title="Yalnızca kaydı kaldır"
            aria-label="Yalnızca kaydı kaldır"
            onclick={() => onDelete(job.id)}
          >
            ✕
          </button>
        {/if}
      {:else if downloading}
        <button type="button" class="btn ghost small" onclick={() => onPause(job.id)}>
          Duraklat
        </button>
        <button type="button" class="btn ghost small" onclick={() => onCancel(job.id)}>
          İptal
        </button>
      {:else if active && !job.delivery_pending}
        <button type="button" class="btn ghost small" onclick={() => onCancel(job.id)}>
          İptal
        </button>
      {:else if job.state === 'paused'}
        <button type="button" class="btn primary small" onclick={() => onResume(job.id)}>
          Devam Et
        </button>
        <button type="button" class="btn ghost small" onclick={() => onCancel(job.id)}>
          İptal
        </button>
      {:else if job.state === 'failed' || job.state === 'cancelled'}
        <button type="button" class="btn primary small" onclick={() => onResume(job.id)}>
          Tekrar Dene
        </button>
        <button
          type="button"
          class="icon-btn"
          title="Listeden kaldır"
          aria-label="Listeden kaldır"
          onclick={() => onDelete(job.id)}
        >
          ✕
        </button>
      {:else if job.state === 'completed'}
        {#if job.output_path}
          <button type="button" class="btn ghost small" onclick={() => onShowFolder(job.output_path)}>
            Klasörde Göster
          </button>
        {/if}
        <button
          type="button"
          class="icon-btn"
          title="Kayıttan kaldır"
          aria-label="Kayıttan kaldır"
          onclick={() => onDelete(job.id)}
        >
          ✕
        </button>
      {/if}
    </div>
  </div>

  {#if job.state === 'failed' && job.error_message && !expanded}
    <p class="err-inline">{job.error_message}</p>
  {/if}

  {#if job.state === 'completed' && job.delivery_warning}
    <p class="delivery-note">{job.delivery_warning}</p>
  {/if}

  {#if expanded}
    <DetailDrawer
      engineKind={job.engine_kind}
      formatProfile={job.format_profile}
      videoDone={job.video_done}
      videoTotal={job.video_total}
      audioDone={job.audio_done}
      audioTotal={job.audio_total}
      rateLimitHits={job.rate_limit_hits}
      targetPath={job.output_path ?? job.output_dir}
      sourceUrl={job.source_url}
      errorMessage={job.error_message}
      updatedAt={job.updated_at}
    />
  {/if}
</article>

<style>
  .card {
    background: var(--bg-card);
    border: 1px solid var(--border-subtle);
    border-radius: 11px;
    padding: 12px 14px;
    transition: border-color 120ms ease;
  }

  .card:hover {
    border-color: var(--border-strong);
  }

  .card-main {
    display: flex;
    align-items: center;
    gap: 12px;
  }

  .thumb-toggle {
    padding: 0;
    border: none;
    background: transparent;
    border-radius: 7px;
    flex-shrink: 0;
  }

  .center {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .title-row {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .state-chip {
    font-size: 11px;
    font-weight: 600;
    padding: 2px 7px;
    border-radius: 999px;
    background: var(--bg-drawer);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .state-chip.downloading {
    background: var(--accent-soft);
    color: var(--accent);
  }

  .state-chip.completed {
    background: var(--success-soft);
    color: var(--state-success);
  }

  .state-chip.muxing,
  .state-chip.verifying {
    background: var(--process-soft);
    color: var(--state-process);
  }

  .state-chip.rate_limited,
  .state-chip.paused {
    background: var(--warning-soft);
    color: var(--state-warning);
  }

  .state-chip.failed {
    background: var(--danger-soft);
    color: var(--state-danger);
  }

  .meta-toggle {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
    padding: 0;
    border: none;
    background: transparent;
    color: var(--text-secondary);
    font-size: 12px;
    text-align: left;
  }

  .meta-toggle:hover {
    color: var(--text-primary);
  }

  .chev {
    color: var(--text-muted);
    font-size: 11px;
  }

  .progress-row {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 2px;
  }

  .track {
    flex: 1;
    height: 6px;
    border-radius: 999px;
    background: var(--bg-sidebar);
    overflow: hidden;
  }

  .fill {
    height: 100%;
    background: var(--text-muted);
    transition: width 120ms linear;
  }

  .fill.active {
    background: var(--progress-gradient);
  }

  .fill.paused {
    background: var(--state-warning);
  }

  .fill.process {
    background: var(--state-process);
  }

  .pct {
    font-size: 11.5px;
    font-weight: 600;
    color: var(--text-secondary);
    min-width: 48px;
    text-align: right;
  }

  .actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .delivery-note {
    margin: 8px 0 0;
    font-size: 12px;
    color: var(--state-warning);
  }

  .err-inline {
    margin: 8px 0 0;
    font-size: 12px;
    color: var(--danger-text);
  }
</style>
