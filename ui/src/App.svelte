<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import type { UnlistenFn } from '@tauri-apps/api/event';
  import ArchiveView from './lib/components/ArchiveView.svelte';
  import DownloadsView from './lib/components/DownloadsView.svelte';
  import Omnibar from './lib/components/Omnibar.svelte';
  import ReadyView from './lib/components/ReadyView.svelte';
  import SettingsModal from './lib/components/SettingsModal.svelte';
  import Sidebar from './lib/components/Sidebar.svelte';
  import {
    applyThemeAttribute,
    chooseInitialTab,
    DEFAULT_APP_SETTINGS,
    isTerminalJobState,
    omitLiveKey,
    pruneTerminalLiveEntries
  } from './lib/appHelpers';
  import { initBridgeInbox } from './lib/bridgeEvents';
  import * as ipc from './lib/ipc';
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
    MediaSelection,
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
  let deliveryWarnings = $state<string[]>([]);
  let errorMsg = $state<string | null>(null);
  let drmWarning = $state<BridgeDrmWarningDto | null>(null);

  let toolStatus = $state<ToolStatusDto | null>(null);
  let toolInstallNote = $state<ToolInstallProgressDto | null>(null);
  let ytdlpProgress = $state<YtdlpUpdateProgressDto | null>(null);
  let ytdlpResult = $state<YtdlpUpdateResultDto | null>(null);
  let ytdlpError = $state<string | null>(null);
  let appSettings = $state<AppSettingsDto>({ ...DEFAULT_APP_SETTINGS });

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

  function applyBridgeBatch(batch: BridgeConsumeBatchDto) {
    if (batch.ready_items.length > 0) {
      const existingTokens = new Set(readyItems.map((i) => i.token));
      const fresh = batch.ready_items.filter((i) => !existingTokens.has(i.token));
      if (fresh.length > 0) {
        readyItems = [...fresh, ...readyItems];
      }
    }
    if (batch.started_jobs.length > 0) {
      const nextMap = { ...liveMap };
      for (const ev of batch.started_jobs) {
        if (!nextMap[ev.job_id]) nextMap[ev.job_id] = ev;
      }
      liveMap = nextMap;
      void refreshJobs();
    }
    if (batch.drm_warnings.length > 0) drmWarning = batch.drm_warnings[0];
    if (batch.errors.length > 0) errorMsg = batch.errors[0];
    if (batch.started_jobs.length > 0) activeTab = 'downloads';
    else if (batch.ready_items.length > 0) activeTab = 'ready';
  }

  onMount(async () => {
    unlistenJob = await ipc.onJobProgress((ev) => {
      if (ev.delivery_warning) {
        deliveryWarnings.push(`${ev.title} — ${ev.delivery_warning}`);
      }
      liveMap = { ...liveMap, [ev.job_id]: ev };
      if (isTerminalJobState(ev.state)) void refreshJobs();
    });
    unlistenTool = await ipc.onToolInstallProgress((ev) => {
      toolInstallNote = ev;
    });
    unlistenYtdlp = await ipc.onYtdlpUpdateProgress((ev) => {
      ytdlpProgress = ev;
    });
    unlistenBridge = await initBridgeInbox(applyBridgeBatch);

    try {
      const [tools, settings] = await Promise.all([ipc.getToolStatus(), ipc.getAppSettings()]);
      toolStatus = tools;
      appSettings = settings;
      formatProfile = settings.default_format_profile;
      applyThemeAttribute(settings.theme);
    } catch (err) {
      errorMsg = String(err);
    }
    await refreshJobs();
    activeTab = chooseInitialTab(downloadViews.length, readyItems.length, archiveTotalCompleted);
  });

  onDestroy(() => {
    unlistenJob?.();
    unlistenTool?.();
    unlistenYtdlp?.();
    unlistenBridge?.();
  });

  async function refreshJobs() {
    try {
      const list = await ipc.listRecentJobs();
      recentJobs = list;
      liveMap = pruneTerminalLiveEntries(liveMap, list);
    } catch {
      // ignore transient read failure
    }
  }

  async function handleSaveSettings(next: AppSettingsDto) {
    const saved = await ipc.updateAppSettings(next);
    appSettings = saved;
    formatProfile = saved.default_format_profile;
    applyThemeAttribute(saved.theme);
  }

  async function handleInstallTools() {
    installingTools = true;
    errorMsg = null;
    try {
      toolStatus = await ipc.ensureToolsInstalled();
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
      ytdlpResult = await ipc.updateYtdlp();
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
      const item = await ipc.resolveUrl(target, formatProfile);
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
    const updated = await ipc.renameResolvedMedia(token, newTitle);
    readyItems = readyItems.map((item) => (item.token === token ? updated : item));
  }

  async function handleUpdateSelection(token: string, selection: MediaSelection) {
    errorMsg = null;
    try {
      const updated = await ipc.updateResolvedSelection(token, selection);
      readyItems = readyItems.map((item) => (item.token === token ? updated : item));
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleRemoveReady(token: string) {
    readyItems = readyItems.filter((item) => item.token !== token);
    try {
      await ipc.removeResolvedMedia(token);
    } catch {
      // ignore if already expired
    }
  }

  async function handleStartDownload(token: string) {
    const picked = readyItems.find((r) => r.token === token);
    if (!picked) return;
    errorMsg = null;
    try {
      const jobId = await ipc.startDownload(token);
      readyItems = readyItems.filter((r) => r.token !== token);
      if (!liveMap[jobId]) {
        liveMap = { ...liveMap, [jobId]: createQueuedJobEvent(picked, jobId) };
      }
      activeTab = 'downloads';
      void refreshJobs();
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleRenameJob(jobId: string, newTitle: string) {
    const updated = await ipc.renameJobTitle(jobId, newTitle);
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
      await ipc.pauseDownload(jobId);
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleResume(jobId: string) {
    errorMsg = null;
    try {
      await ipc.resumeDownload(jobId);
      activeTab = 'downloads';
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleCancel(jobId: string) {
    try {
      await ipc.cancelDownload(jobId);
      void refreshJobs();
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleDeleteJob(jobId: string) {
    errorMsg = null;
    try {
      await ipc.deleteJob(jobId);
      recentJobs = recentJobs.filter((j) => j.id !== jobId);
      liveMap = omitLiveKey(liveMap, jobId);
    } catch (err) {
      errorMsg = String(err);
    }
  }

  async function handleShowFolder(path: string | null) {
    if (!path) return;
    try {
      await ipc.showInFolder(path);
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
      {#each deliveryWarnings as warning, index}
        <div class="delivery-notice" role="status">
          <span>{warning}</span>
          <button type="button" class="icon-btn" aria-label="Altyazı bildirimini kapat"
            onclick={() => deliveryWarnings.splice(index, 1)}>✕</button>
        </div>
      {/each}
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
          onUpdateSelection={handleUpdateSelection}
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
          onDelete={handleDeleteJob}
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
          onDelete={handleDeleteJob}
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
    onPickDir={ipc.pickDownloadDir}
    onUpdateYtdlp={handleUpdateYtdlp}
    onOpenLogs={ipc.openLogsFolder}
  />
</div>

<style>
  .delivery-notice {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 8px 12px;
    margin-bottom: 10px;
    border-radius: 8px;
    background: var(--warning-soft);
    color: var(--text-primary);
    font-size: 13px;
    overflow-wrap: anywhere;
  }
</style>
