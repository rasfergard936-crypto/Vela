<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import type { UnlistenFn } from '@tauri-apps/api/event';
  import {
    cancelDownload,
    ensureToolsInstalled,
    getToolStatus,
    listRecentJobs,
    onJobProgress,
    onToolInstallProgress,
    resolveUrl,
    showInFolder,
    startDownload
  } from './lib/ipc';
  import {
    formatBytes,
    formatBytesProgress,
    formatDuration,
    formatSpeed,
    isActiveState,
    stateLabel
  } from './lib/format';
  import type {
    JobProgressEvent,
    JobSummaryDto,
    ResolvedMediaDto,
    ToolInstallProgressDto,
    ToolStatusDto
  } from './lib/types';

  let urlInput = $state('');
  let resolving = $state(false);
  let installingTools = $state(false);
  let errorMsg = $state<string | null>(null);
  let toolStatus = $state<ToolStatusDto | null>(null);
  let toolInstallNote = $state<ToolInstallProgressDto | null>(null);
  let resolved = $state<ResolvedMediaDto | null>(null);
  let activeJob = $state<JobProgressEvent | null>(null);
  let recentJobs = $state<JobSummaryDto[]>([]);

  const visibleRecentJobs = $derived(
    activeJob ? recentJobs.filter((j) => j.id !== activeJob?.job_id) : recentJobs
  );

  let unlistenJob: UnlistenFn | null = null;
  let unlistenTool: UnlistenFn | null = null;

  onMount(async () => {
    unlistenJob = await onJobProgress((ev) => {
      activeJob = ev;
      if (!isActiveState(ev.state)) {
        void refreshJobs();
      }
    });
    unlistenTool = await onToolInstallProgress((ev) => {
      toolInstallNote = ev;
    });
    try {
      toolStatus = await getToolStatus();
    } catch (err) {
      errorMsg = String(err);
    }
    await refreshJobs();
  });

  onDestroy(() => {
    unlistenJob?.();
    unlistenTool?.();
  });

  async function refreshJobs() {
    try {
      recentJobs = await listRecentJobs();
    } catch {
      // ignore initial read failure
    }
  }

  async function handleInstallTools() {
    installingTools = true;
    errorMsg = null;
    try {
      toolStatus = await ensureToolsInstalled();
    } catch (err) {
      errorMsg = String(err);
    } finally {
      installingTools = false;
    }
  }

  async function handleResolve(e?: SubmitEvent) {
    e?.preventDefault();
    const target = urlInput.trim();
    if (!target || resolving) return;
    resolving = true;
    errorMsg = null;
    resolved = null;
    try {
      resolved = await resolveUrl(target);
    } catch (err) {
      errorMsg = String(err);
    } finally {
      resolving = false;
    }
  }

  async function handleStartDownload() {
    if (!resolved) return;
    errorMsg = null;
    const picked = resolved;
    try {
      const jobId = await startDownload(picked.token);
      activeJob = {
        job_id: jobId,
        title: picked.title,
        engine_kind: picked.engine_kind,
        state: 'queued',
        percent: 0,
        speed_bps: 0,
        video_done: 0,
        video_total: 0,
        audio_done: 0,
        audio_total: 0,
        downloaded_bytes: 0,
        total_bytes_est: null,
        output_path: null,
        error_message: null
      };
      resolved = null;
      void refreshJobs();
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleCancel() {
    if (!activeJob) return;
    try {
      await cancelDownload(activeJob.job_id);
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleShowFolder(path: string | null) {
    if (!path) return;
    try {
      await showInFolder(path);
    } catch (err) {
      errorMsg = String(err);
    }
  }
</script>

<main class="shell">
  <header class="topbar">
    <div class="brand">
      <span class="dot"></span>
      <h1>Vela</h1>
      <span class="subtitle">Faz 1.5</span>
    </div>

    <div class="tool-badge">
      {#if toolStatus?.all_ready}
        <span class="pill ok">Araçlar Hazır</span>
      {:else}
        <button class="btn ghost" disabled={installingTools} onclick={handleInstallTools}>
          {installingTools ? toolInstallNote?.step ?? 'Kuruluyor...' : 'Araçları Kur'}
        </button>
      {/if}
    </div>
  </header>

  <form class="omnibar" onsubmit={handleResolve}>
    <input
      type="url"
      placeholder="Video veya .m3u8 / .mp4 URL'si yapıştırın..."
      bind:value={urlInput}
      disabled={resolving}
    />
    <button class="btn primary" type="submit" disabled={resolving || !urlInput.trim()}>
      {resolving ? 'Çözümleniyor...' : 'Çözümle'}
    </button>
  </form>

  {#if errorMsg}
    <section class="banner error">{errorMsg}</section>
  {/if}

  {#if resolved}
    <section class="card preview">
      <div class="meta">
        <h2>{resolved.title}</h2>
        <p class="muted tabular">
          {resolved.summary} · Süre: {formatDuration(resolved.duration_secs)}
        </p>
        <p class="path">Kayıt: <code>{resolved.default_output_dir}</code></p>
      </div>
      <button class="btn primary" onclick={handleStartDownload}>İndir</button>
    </section>
  {/if}

  {#if activeJob}
    <section class="card active">
      <div class="row-top">
        <div>
          <h3>{activeJob.title}</h3>
          <span class="state-chip {activeJob.state}">{stateLabel(activeJob.state)}</span>
        </div>
        <div class="stats tabular">
          <span class="pct">%{activeJob.percent.toFixed(1)}</span>
          {#if activeJob.state === 'downloading' || activeJob.state === 'rate_limited'}
            <span class="muted">{formatSpeed(activeJob.speed_bps)}</span>
          {/if}
        </div>
      </div>

      <div class="track">
        <div class="fill" style="width: {Math.min(100, Math.max(0, activeJob.percent))}%"></div>
      </div>

      <div class="row-bottom">
        <span class="muted tabular">
          {#if activeJob.engine_kind === 'native_hls' && (activeJob.video_total > 0 || activeJob.audio_total > 0)}
            Video: {activeJob.video_done}/{activeJob.video_total}
            {#if activeJob.audio_total > 0}
              · Ses: {activeJob.audio_done}/{activeJob.audio_total}
            {/if}
            · {formatBytesProgress(activeJob.downloaded_bytes, activeJob.total_bytes_est)}
          {:else if activeJob.state === 'completed'}
            {formatBytes(activeJob.downloaded_bytes)}
          {:else}
            {formatBytesProgress(activeJob.downloaded_bytes, activeJob.total_bytes_est)}
          {/if}
        </span>
        <div class="actions">
          {#if isActiveState(activeJob.state)}
            <button class="btn ghost" onclick={handleCancel}>İptal</button>
          {:else if activeJob.state === 'completed' && activeJob.output_path}
            <button class="btn primary" onclick={() => handleShowFolder(activeJob?.output_path ?? null)}>
              Klasörde Göster
            </button>
          {/if}
        </div>
      </div>

      {#if activeJob.error_message}
        <p class="err-inline">{activeJob.error_message}</p>
      {/if}
    </section>
  {/if}

  {#if visibleRecentJobs.length > 0}
    <section class="recent">
      <h4>Son İndirmeler</h4>
      <div class="list">
        {#each visibleRecentJobs as job (job.id)}
          <div class="recent-item">
            <div class="recent-info">
              <span class="recent-title">{job.title}</span>
              <span class="muted tabular">
                {stateLabel(job.state)} · %{job.progress_pct.toFixed(0)} · {formatBytes(job.downloaded_bytes)}
              </span>
              {#if job.state === 'failed' && job.error_message}
                <span class="err-inline">{job.error_message}</span>
              {/if}
            </div>
            {#if job.state === 'completed' && job.output_path}
              <button class="btn ghost small" onclick={() => handleShowFolder(job.output_path)}>
                Klasörde Göster
              </button>
            {/if}
          </div>
        {/each}
      </div>
    </section>
  {/if}
</main>
