<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import type { UnlistenFn } from '@tauri-apps/api/event';
  import ArchiveView from './lib/components/ArchiveView.svelte';
  import DownloadsView from './lib/components/DownloadsView.svelte';
  import Omnibar from './lib/components/Omnibar.svelte';
  import ReadyView from './lib/components/ReadyView.svelte';
  import SettingsModal from './lib/components/SettingsModal.svelte';
  import Sidebar from './lib/components/Sidebar.svelte';
  import { initBridgeInbox } from './lib/bridgeEvents';
  import {
    cancelDownload,
    ensureToolsInstalled,
    getAppSettings,
    getToolStatus,
    listRecentJobs,
    onJobProgress,
    onToolInstallProgress,
    onYtdlpUpdateProgress,
    openLogsFolder,
    pauseDownload,
    pickDownloadDir,
    removeResolvedMedia,
    renameJobTitle,
    renameResolvedMedia,
    resolveUrl,
    resumeDownload,
    showInFolder,
    startDownload,
    updateAppSettings,
    updateYtdlp
  } from './lib/ipc';
  import {
    countActiveDownloads,
    createQueuedJobEvent,
    filterArchive,
    mergeJobViews,
    partitionDownloads,
    sumActiveSpeedBps
  } from './lib/jobState';
  import type {
    ActiveTab,
    AppSettingsDto,
    ArchiveStatusFilter,
    BridgeConsumeBatchDto,
    BridgeDrmWarningDto,
    FormatProfile,
    JobProgressEvent,
    JobSummaryDto,
    ResolvedMediaDto,
    ToolInstallProgressDto,
    ToolStatusDto,
    YtdlpUpdateProgressDto,
    YtdlpUpdateResultDto
  } from './lib/types';

  let activeTab = $state<ActiveTab>('downloads');
  let urlInput = $state('');
  let formatProfile = $state<FormatProfile>('mp4_universal');
  let resolving = $state(false);
  let installingTools = $state(false);
  let updatingYtdlp = $state(false);
  let settingsOpen = $state(false);
  let errorMsg = $state<string | null>(null);
  let drmWarning = $state<BridgeDrmWarningDto | null>(null);

  let toolStatus = $state<ToolStatusDto | null>(null);
  let toolInstallNote = $state<ToolInstallProgressDto | null>(null);
  let ytdlpProgress = $state<YtdlpUpdateProgressDto | null>(null);
  let ytdlpResult = $state<YtdlpUpdateResultDto | null>(null);
  let ytdlpError = $state<string | null>(null);

  let appSettings = $state<AppSettingsDto>({
    download_dir: '',
    default_format_profile: 'mp4_universal',
    speed_profile: 'smart',
    max_bandwidth_mbps: null,
    theme: 'obsidian',
    notifications_enabled: true
  });

  let readyItems = $state<ResolvedMediaDto[]>([]);
  let recentJobs = $state<JobSummaryDto[]>([]);
  let liveMap = $state<Record<string, JobProgressEvent>>({});

  let archiveSearch = $state('');
  let archiveFormatFilter = $state<FormatProfile | 'all'>('all');
  let archiveStatusFilter = $state<ArchiveStatusFilter>('completed');

  const mergedViews = $derived(mergeJobViews(recentJobs, liveMap));
  const downloadViews = $derived(partitionDownloads(mergedViews));
  const archiveTotalCompleted = $derived(
    mergedViews.filter((v) => v.state === 'completed').length
  );
  const archiveFilteredViews = $derived(
    filterArchive(mergedViews, archiveSearch, archiveFormatFilter, archiveStatusFilter)
  );
  const activeDownloadsCount = $derived(countActiveDownloads(mergedViews));
  const totalSpeedBps = $derived(sumActiveSpeedBps(mergedViews));

  let unlistenJob: UnlistenFn | null = null;
  let unlistenTool: UnlistenFn | null = null;
  let unlistenYtdlp: UnlistenFn | null = null;
  let unlistenBridge: UnlistenFn | null = null;

  function applyTheme(theme: AppSettingsDto['theme']) {
    document.documentElement.setAttribute('data-theme', theme);
  }

  function applyBridgeBatch(batch: BridgeConsumeBatchDto) {
    if (batch.ready_items.length > 0) {
      readyItems = [...batch.ready_items, ...readyItems];
    }
    if (batch.started_jobs.length > 0) {
      const nextMap = { ...liveMap };
      for (const ev of batch.started_jobs) {
        nextMap[ev.job_id] = ev;
      }
      liveMap = nextMap;
      void refreshJobs();
    }
    if (batch.drm_warnings.length > 0) {
      drmWarning = batch.drm_warnings[0];
    }
    if (batch.errors.length > 0) {
      errorMsg = batch.errors[0];
    }
    if (batch.started_jobs.length > 0) {
      activeTab = 'downloads';
    } else if (batch.ready_items.length > 0) {
      activeTab = 'ready';
    }
  }

  onMount(async () => {
    unlistenJob = await onJobProgress((ev) => {
      liveMap = { ...liveMap, [ev.job_id]: ev };
      if (ev.state === 'completed' || ev.state === 'failed' || ev.state === 'cancelled') {
        void refreshJobs();
      }
    });
    unlistenTool = await onToolInstallProgress((ev) => {
      toolInstallNote = ev;
    });
    unlistenYtdlp = await onYtdlpUpdateProgress((ev) => {
      ytdlpProgress = ev;
    });
    unlistenBridge = await initBridgeInbox(applyBridgeBatch);

    try {
      const [tools, settings] = await Promise.all([getToolStatus(), getAppSettings()]);
      toolStatus = tools;
      appSettings = settings;
      formatProfile = settings.default_format_profile;
      applyTheme(settings.theme);
    } catch (err) {
      errorMsg = String(err);
    }
    await refreshJobs();
    if (downloadViews.length === 0 && archiveTotalCompleted > 0) {
      activeTab = 'archive';
    } else if (downloadViews.length === 0 && readyItems.length === 0) {
      activeTab = 'ready';
    }
  });

  onDestroy(() => {
    unlistenJob?.();
    unlistenTool?.();
    unlistenYtdlp?.();
    unlistenBridge?.();
  });

  async function refreshJobs() {
    try {
      recentJobs = await listRecentJobs();
    } catch {
      // ignore transient read failure
    }
  }

  async function handleSaveSettings(next: AppSettingsDto) {
    const saved = await updateAppSettings(next);
    appSettings = saved;
    formatProfile = saved.default_format_profile;
    applyTheme(saved.theme);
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

  async function handleUpdateYtdlp() {
    updatingYtdlp = true;
    ytdlpError = null;
    ytdlpResult = null;
    try {
      ytdlpResult = await updateYtdlp();
    } catch (err) {
      ytdlpError = String(err);
    } finally {
      updatingYtdlp = false;
    }
  }

  async function handleResolve(overrideUrl?: string) {
    const target = (overrideUrl ?? urlInput).trim();
    if (!target || resolving) return;
    resolving = true;
    errorMsg = null;
    try {
      const item = await resolveUrl(target, formatProfile);
      readyItems = [item, ...readyItems];
      urlInput = '';
      activeTab = 'ready';
    } catch (err) {
      errorMsg = String(err);
    } finally {
      resolving = false;
    }
  }

  async function handleRenameReady(token: string, newTitle: string) {
    const updated = await renameResolvedMedia(token, newTitle);
    readyItems = readyItems.map((item) => (item.token === token ? updated : item));
  }

  async function handleRemoveReady(token: string) {
    readyItems = readyItems.filter((item) => item.token !== token);
    try {
      await removeResolvedMedia(token);
    } catch {
      // ignore if already expired
    }
  }

  async function handleStartDownload(token: string) {
    const picked = readyItems.find((r) => r.token === token);
    if (!picked) return;
    errorMsg = null;
    try {
      const jobId = await startDownload(token);
      readyItems = readyItems.filter((r) => r.token !== token);
      liveMap = { ...liveMap, [jobId]: createQueuedJobEvent(picked, jobId) };
      activeTab = 'downloads';
      void refreshJobs();
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleRenameJob(jobId: string, newTitle: string) {
    const updated = await renameJobTitle(jobId, newTitle);
    recentJobs = recentJobs.map((j) => (j.id === jobId ? updated : j));
    if (liveMap[jobId]) {
      liveMap = {
        ...liveMap,
        [jobId]: { ...liveMap[jobId], title: updated.title, output_path: updated.output_path }
      };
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
      activeTab = 'downloads';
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

<div class="studio-shell">
  <Sidebar
    {activeTab}
    readyCount={readyItems.length}
    downloadsCount={downloadViews.length}
    {activeDownloadsCount}
    archiveCount={archiveTotalCompleted}
    {totalSpeedBps}
    {toolStatus}
    {installingTools}
    {toolInstallNote}
    onSelectTab={(tab) => (activeTab = tab)}
    onInstallTools={handleInstallTools}
    onOpenSettings={() => (settingsOpen = true)}
  />

  <main class="workspace">
    <Omnibar
      {urlInput}
      {formatProfile}
      {resolving}
      {errorMsg}
      {drmWarning}
      onUrlChange={(val) => (urlInput = val)}
      onFormatChange={(p) => (formatProfile = p)}
      onResolve={handleResolve}
      onDismissError={() => (errorMsg = null)}
      onDismissDrm={() => (drmWarning = null)}
    />

    <section class="workspace-body">
      {#if activeTab === 'ready'}
        <div class="section-header">
          <h2>Hazır Medyalar</h2>
          <span class="section-count tabular">{readyItems.length} öğe</span>
        </div>
        <ReadyView
          items={readyItems}
          onStart={handleStartDownload}
          onRemove={handleRemoveReady}
          onRename={handleRenameReady}
        />
      {:else if activeTab === 'downloads'}
        <div class="section-header">
          <h2>İndirmeler</h2>
          <span class="section-count tabular">{downloadViews.length} görev</span>
        </div>
        <DownloadsView
          items={downloadViews}
          onPause={handlePause}
          onResume={handleResume}
          onCancel={handleCancel}
          onShowFolder={handleShowFolder}
          onRename={handleRenameJob}
        />
      {:else}
        <div class="section-header">
          <h2>Arşiv</h2>
          <span class="section-count tabular">{archiveFilteredViews.length} kayıt</span>
        </div>
        <ArchiveView
          items={archiveFilteredViews}
          searchQuery={archiveSearch}
          formatFilter={archiveFormatFilter}
          statusFilter={archiveStatusFilter}
          onSearchChange={(q) => (archiveSearch = q)}
          onFormatFilterChange={(f) => (archiveFormatFilter = f)}
          onStatusFilterChange={(s) => (archiveStatusFilter = s)}
          onPause={handlePause}
          onResume={handleResume}
          onCancel={handleCancel}
          onShowFolder={handleShowFolder}
          onRename={handleRenameJob}
        />
      {/if}
    </section>
  </main>

  <SettingsModal
    open={settingsOpen}
    settings={appSettings}
    ytdlpReady={toolStatus?.yt_dlp_ready ?? false}
    {updatingYtdlp}
    {ytdlpProgress}
    {ytdlpResult}
    {ytdlpError}
    onClose={() => (settingsOpen = false)}
    onSave={handleSaveSettings}
    onPickDir={pickDownloadDir}
    onUpdateYtdlp={handleUpdateYtdlp}
    onOpenLogs={openLogsFolder}
  />
</div>
