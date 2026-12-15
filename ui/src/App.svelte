<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import type { UnlistenFn } from '@tauri-apps/api/event';
  import TransferControls from './lib/TransferControls.svelte';
  import {
    cancelDownload,
    ensureToolsInstalled,
    getToolStatus,
    getTransferSettings,
    listRecentJobs,
    onJobProgress,
    onToolInstallProgress,
    pauseDownload,
    resolveUrl,
    resumeDownload,
    showInFolder,
    startDownload,
    updateTransferSettings
  } from './lib/ipc';
  import {
    formatBytes,
    formatBytesProgress,
    formatDuration,
    formatProfileLabel,
    formatSpeed,
    isActiveState,
    stateLabel
  } from './lib/format';
  import type {
    FormatProfile,
    JobProgressEvent,
    JobSummaryDto,
    ResolvedMediaDto,
    SpeedProfile,
    ToolInstallProgressDto,
    ToolStatusDto
  } from './lib/types';

  let urlInput = $state('');
  let formatProfile = $state<FormatProfile>('mp4_universal');
  let speedProfile = $state<SpeedProfile>('smart');
  let maxBandwidthMbps = $state<number | null>(null);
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
      const [tools, settings] = await Promise.all([getToolStatus(), getTransferSettings()]);
      toolStatus = tools;
      speedProfile = settings.speed_profile;
      maxBandwidthMbps = settings.max_bandwidth_mbps;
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

  async function handleSettingsChange(speed: SpeedProfile, maxMbps: number | null) {
    speedProfile = speed;
    maxBandwidthMbps = maxMbps;
    try {
      const saved = await updateTransferSettings({
        speed_profile: speed,
        max_bandwidth_mbps: maxMbps
      });
      speedProfile = saved.speed_profile;
      maxBandwidthMbps = saved.max_bandwidth_mbps;
    } catch (err) {
      errorMsg = String(err);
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
      resolved = await resolveUrl(target, formatProfile);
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

  async function handlePause(jobId: string) {
    errorMsg = null;
    try {
      await pauseDownload(jobId);
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleResume(jobId: string) {
    errorMsg = null;
    try {
      await resumeDownload(jobId);
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleCancel(jobId: string) {
    try {
      await cancelDownload(jobId);
      void refreshJobs();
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
      <span class="subtitle">Faz 2</span>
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
      placeholder="Video veya .m3u8 / .mpd / .mp4 URL'si yapıştırın..."
      bind:value={urlInput}
      disabled={resolving}
    />
    <button class="btn primary" type="submit" disabled={resolving || !urlInput.trim()}>
      {resolving ? 'Çözümleniyor...' : 'Çözümle'}
    </button>
  </form>

  <TransferControls
    {formatProfile}
    {speedProfile}
    {maxBandwidthMbps}
    onFormatChange={(p) => (formatProfile = p)}
    onSettingsChange={handleSettingsChange}
  />

  {#if errorMsg}
    <section class="banner error">{errorMsg}</section>
  {/if}

  {#if resolved}
    <section class="card preview">
      <div class="meta">
        <h2>{resolved.title}</h2>
        <p class="muted tabular">
          {resolved.summary} · {formatProfileLabel(resolved.format_profile)} · Süre: {formatDuration(resolved.duration_secs)}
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
          {#if (activeJob.engine_kind === 'native_hls' || activeJob.engine_kind === 'native_dash') && (activeJob.video_total > 0 || activeJob.audio_total > 0)}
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
          {#if activeJob.state === 'downloading' || activeJob.state === 'rate_limited'}
            <button class="btn ghost" onclick={() => handlePause(activeJob!.job_id)}>Duraklat</button>
            <button class="btn ghost" onclick={() => handleCancel(activeJob!.job_id)}>İptal</button>
          {:else if isActiveState(activeJob.state)}
            <button class="btn ghost" onclick={() => handleCancel(activeJob!.job_id)}>İptal</button>
          {:else if activeJob.state === 'paused'}
            <button class="btn primary" onclick={() => handleResume(activeJob!.job_id)}>Devam Et</button>
            <button class="btn ghost" onclick={() => handleCancel(activeJob!.job_id)}>İptal</button>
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
                {stateLabel(job.state)} · {formatProfileLabel(job.format_profile)} · %{job.progress_pct.toFixed(0)} · {formatBytes(job.downloaded_bytes)}
              </span>
              {#if job.state === 'failed' && job.error_message}
                <span class="err-inline">{job.error_message}</span>
              {/if}
            </div>
            <div class="actions">
              {#if job.state === 'paused'}
                <button class="btn primary small" onclick={() => handleResume(job.id)}>Devam Et</button>
                <button class="btn ghost small" onclick={() => handleCancel(job.id)}>İptal</button>
              {:else if job.state === 'completed' && job.output_path}
                <button class="btn ghost small" onclick={() => handleShowFolder(job.output_path)}>
                  Klasörde Göster
                </button>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    </section>
  {/if}
</main>
