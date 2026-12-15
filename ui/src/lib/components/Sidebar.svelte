<script lang="ts">
  import { formatSpeed } from '../format';
  import type { ActiveTab, ToolInstallProgressDto, ToolStatusDto } from '../types';

  interface Props {
    activeTab: ActiveTab;
    readyCount: number;
    activeDownloadsCount: number;
    downloadsCount: number;
    archiveCount: number;
    totalSpeedBps: number;
    toolStatus: ToolStatusDto | null;
    installingTools: boolean;
    toolInstallNote: ToolInstallProgressDto | null;
    onSelectTab: (tab: ActiveTab) => void;
    onInstallTools: () => void;
    onOpenSettings: () => void;
  }

  let {
    activeTab,
    readyCount,
    activeDownloadsCount,
    downloadsCount,
    archiveCount,
    totalSpeedBps,
    toolStatus,
    installingTools,
    toolInstallNote,
    onSelectTab,
    onInstallTools,
    onOpenSettings
  }: Props = $props();
</script>

<aside class="sidebar">
  <div class="brand">
    <span class="brand-dot"></span>
    <span class="brand-name">Vela</span>
  </div>

  <nav class="nav" aria-label="Ana sekmeler">
    <button
      type="button"
      class="nav-item"
      class:active={activeTab === 'ready'}
      onclick={() => onSelectTab('ready')}
    >
      <span>Hazır</span>
      {#if readyCount > 0}
        <span class="badge tabular">{readyCount}</span>
      {/if}
    </button>

    <button
      type="button"
      class="nav-item"
      class:active={activeTab === 'downloads'}
      onclick={() => onSelectTab('downloads')}
    >
      <span>İndirmeler</span>
      {#if activeDownloadsCount > 0}
        <span class="badge live tabular">{activeDownloadsCount}</span>
      {:else if downloadsCount > 0}
        <span class="badge tabular">{downloadsCount}</span>
      {/if}
    </button>

    <button
      type="button"
      class="nav-item"
      class:active={activeTab === 'archive'}
      onclick={() => onSelectTab('archive')}
    >
      <span>Arşiv</span>
      {#if archiveCount > 0}
        <span class="badge tabular">{archiveCount}</span>
      {/if}
    </button>
  </nav>

  <div class="sidebar-footer">
    <div class="speed-box">
      <span class="footer-label">Toplam Hız</span>
      <span class="speed-val tabular" class:active={totalSpeedBps > 0}>
        {formatSpeed(totalSpeedBps)}
      </span>
    </div>

    <div class="tool-box">
      {#if toolStatus?.all_ready}
        <div class="tool-ready">
          <span class="status-led ok"></span>
          <span>yt-dlp · FFmpeg</span>
        </div>
      {:else}
        <button
          type="button"
          class="btn ghost small full"
          disabled={installingTools}
          onclick={onInstallTools}
        >
          {#if installingTools}
            {toolInstallNote?.step ?? 'Kuruluyor...'}
          {:else}
            Araçları Kur
          {/if}
        </button>
      {/if}
    </div>

    <button type="button" class="settings-btn" onclick={onOpenSettings}>
      <span>Ayarlar</span>
      <span class="gear" aria-hidden="true">⚙</span>
    </button>
  </div>
</aside>

<style>
  .sidebar {
    width: 200px;
    background: var(--bg-sidebar);
    border-right: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    padding: 16px 12px;
    gap: 16px;
  }

  .brand {
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 4px 8px 6px;
  }

  .brand-dot {
    width: 10px;
    height: 10px;
    border-radius: 999px;
    background: var(--progress-gradient);
    flex-shrink: 0;
  }

  .brand-name {
    font-family: var(--font-display);
    font-size: 18px;
    font-weight: 700;
    letter-spacing: -0.02em;
    color: var(--text-primary);
  }

  .nav {
    display: flex;
    flex-direction: column;
    gap: 4px;
    flex: 1;
  }

  .nav-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    width: 100%;
    padding: 9px 10px;
    border-radius: 8px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-secondary);
    font-size: 13px;
    font-weight: 500;
    text-align: left;
    transition: background 120ms ease, color 120ms ease;
  }

  .nav-item:hover {
    background: var(--bg-card-hover);
    color: var(--text-primary);
  }

  .nav-item.active {
    background: var(--accent-soft);
    color: var(--accent);
    border-color: rgba(91, 124, 250, 0.25);
    font-weight: 600;
  }

  .badge {
    font-size: 11px;
    padding: 1px 7px;
    border-radius: 999px;
    background: var(--bg-card);
    color: var(--text-secondary);
    border: 1px solid var(--border-subtle);
  }

  .badge.live {
    background: var(--accent);
    color: #ffffff;
    border-color: transparent;
  }

  .sidebar-footer {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding-top: 12px;
    border-top: 1px solid var(--border-subtle);
  }

  .speed-box {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 8px 10px;
    border-radius: 8px;
    background: var(--bg-card);
    border: 1px solid var(--border-subtle);
  }

  .footer-label {
    font-size: 11px;
    color: var(--text-muted);
  }

  .speed-val {
    font-size: 14px;
    font-weight: 600;
    color: var(--text-secondary);
  }

  .speed-val.active {
    color: var(--text-primary);
  }

  .tool-box {
    padding: 2px 4px;
  }

  .tool-ready {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 12px;
    color: var(--text-secondary);
  }

  .status-led {
    width: 7px;
    height: 7px;
    border-radius: 999px;
    flex-shrink: 0;
  }

  .status-led.ok {
    background: var(--state-success);
  }

  .full {
    width: 100%;
  }

  .settings-btn {
    display: flex;
    align-items: center;
    justify-content: space-between;
    width: 100%;
    padding: 8px 10px;
    border-radius: 8px;
    border: 1px solid var(--border-subtle);
    background: var(--bg-card);
    color: var(--text-primary);
    font-size: 12.5px;
    font-weight: 500;
  }

  .settings-btn:hover {
    background: var(--bg-card-hover);
    border-color: var(--border-strong);
  }

  .gear {
    color: var(--text-secondary);
    font-size: 13px;
  }
</style>
