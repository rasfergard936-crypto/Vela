<script lang="ts">
  import type { ArchiveStatusFilter, FormatProfile, JobView } from '../types';
  import MediaCard from './MediaCard.svelte';

  interface Props {
    items: JobView[];
    searchQuery: string;
    formatFilter: FormatProfile | 'all';
    statusFilter: ArchiveStatusFilter;
    onSearchChange: (q: string) => void;
    onFormatFilterChange: (f: FormatProfile | 'all') => void;
    onStatusFilterChange: (s: ArchiveStatusFilter) => void;
    onPause: (jobId: string) => void;
    onResume: (jobId: string) => void;
    onCancel: (jobId: string) => void;
    onDelete: (jobId: string) => void;
    onShowFolder: (path: string | null) => void;
    onRename: (jobId: string, newTitle: string) => Promise<void>;
  }

  let {
    items,
    searchQuery,
    formatFilter,
    statusFilter,
    onSearchChange,
    onFormatFilterChange,
    onStatusFilterChange,
    onPause,
    onResume,
    onCancel,
    onDelete,
    onShowFolder,
    onRename
  }: Props = $props();
</script>

<div class="archive-toolbar">
  <input
    class="search-input"
    type="search"
    placeholder="Arşivde başlık, URL veya dosya yolu ara..."
    value={searchQuery}
    oninput={(e) => onSearchChange((e.currentTarget as HTMLInputElement).value)}
    aria-label="Arşivde ara"
  />

  <select
    class="filter-select"
    value={formatFilter}
    onchange={(e) =>
      onFormatFilterChange((e.currentTarget as HTMLSelectElement).value as FormatProfile | 'all')}
    aria-label="Format filtresi"
  >
    <option value="all">Tüm Formatlar</option>
    <option value="mp4_universal">MP4</option>
    <option value="mkv_original">MKV</option>
    <option value="audio_m4a">M4A</option>
    <option value="audio_mp3">MP3</option>
  </select>

  <select
    class="filter-select"
    value={statusFilter}
    onchange={(e) =>
      onStatusFilterChange(
        (e.currentTarget as HTMLSelectElement).value as ArchiveStatusFilter
      )}
    aria-label="Durum filtresi"
  >
    <option value="completed">Tamamlandı</option>
    <option value="failed">Hatalı</option>
    <option value="cancelled">İptal Edildi</option>
    <option value="all">Tüm Durumlar</option>
  </select>
</div>

{#if items.length === 0}
  <div class="empty-state">
    <h3>Arşiv kaydı bulunamadı</h3>
    <p>Tamamlanan indirmeler otomatik olarak buraya taşınır.</p>
  </div>
{:else}
  <div class="cards-stack">
    {#each items as job (job.id)}
      <MediaCard
        {job}
        {onPause}
        {onResume}
        {onCancel}
        {onDelete}
        {onShowFolder}
        {onRename}
      />
    {/each}
  </div>
{/if}

<style>
  .archive-toolbar {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .search-input {
    flex: 1;
    min-width: 0;
    background: var(--bg-card);
    color: var(--text-primary);
    border: 1px solid var(--border-subtle);
    border-radius: 8px;
    padding: 8px 11px;
    font-size: 13px;
    outline: none;
  }

  .search-input:focus,
  .filter-select:focus {
    border-color: var(--accent);
  }

  .filter-select {
    background: var(--bg-card);
    color: var(--text-primary);
    border: 1px solid var(--border-subtle);
    border-radius: 8px;
    padding: 8px 10px;
    font-size: 12.5px;
    outline: none;
  }
</style>
