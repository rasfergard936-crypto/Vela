<script lang="ts">
  import { formatDuration, formatProfileShort } from '../format';
  import type { MediaSelection, ResolvedMediaDto } from '../types';
  import DetailDrawer from './DetailDrawer.svelte';
  import InlineTitle from './InlineTitle.svelte';
  import MediaThumbnail from './MediaThumbnail.svelte';
  import TrackSelectorRow from './TrackSelectorRow.svelte';

  interface Props {
    item: ResolvedMediaDto;
    onStart: (token: string) => void;
    onRemove: (token: string) => void;
    onRename: (token: string, newTitle: string) => Promise<void>;
    onUpdateSelection: (token: string, selection: MediaSelection) => Promise<void>;
  }

  let { item, onStart, onRemove, onRename, onUpdateSelection }: Props = $props();
  let expanded = $state(false);
  let updatingSelection = $state(false);

  async function handleSelectionChange(next: MediaSelection) {
    updatingSelection = true;
    try {
      await onUpdateSelection(item.token, next);
    } finally {
      updatingSelection = false;
    }
  }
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
        thumbnailUrl={item.thumbnail_url}
        durationSec={item.duration_secs}
        alt={item.title}
      />
    </button>

    <div class="center">
      <div class="title-row">
        <InlineTitle
          title={item.sanitized_title || item.title}
          onCommit={(nextTitle) => onRename(item.token, nextTitle)}
        />
      </div>

      <button
        type="button"
        class="meta-toggle tabular"
        onclick={() => (expanded = !expanded)}
        aria-expanded={expanded}
      >
        <span>{item.summary || 'Hazır'}</span>
        <span>·</span>
        <span>{formatProfileShort(item.format_profile)}</span>
        <span>·</span>
        <span>{formatDuration(item.duration_secs)}</span>
        <span class="chev">{expanded ? '▴' : '▾'}</span>
      </button>
    </div>

    <div class="actions">
      <button type="button" class="btn primary small" disabled={updatingSelection} onclick={() => onStart(item.token)}>
        İndir
      </button>
      <button
        type="button"
        class="icon-btn"
        title="Listeden kaldır"
        aria-label="Listeden kaldır"
        onclick={() => onRemove(item.token)}
      >
        ✕
      </button>
    </div>
  </div>

  <TrackSelectorRow {item} busy={updatingSelection} onChange={handleSelectionChange} />

  {#if expanded}
    <DetailDrawer
      engineKind={item.engine_kind}
      formatProfile={item.format_profile}
      targetPath={`${item.default_output_dir}\\${item.sanitized_title}.${item.container}`}
      sourceUrl={item.source_url}
    />
  {/if}
</article>

<style>
  .card {
    background: var(--bg-card);
    border: 1px solid var(--border-subtle);
    border-radius: 11px;
    padding: 12px 14px;
    transition: border-color 120ms ease, background 120ms ease;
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
    min-width: 0;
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

  .actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }
</style>
