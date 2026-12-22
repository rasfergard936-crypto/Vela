<script lang="ts">
  import type { JobView } from '../types';
  import MediaCard from './MediaCard.svelte';

  interface Props {
    items: JobView[];
    onPause: (jobId: string) => void;
    onResume: (jobId: string) => void;
    onCancel: (jobId: string) => void;
    onDelete: (jobId: string) => void;
    onShowFolder: (path: string | null) => void;
    onRename: (jobId: string, newTitle: string) => Promise<void>;
  }

  let { items, onPause, onResume, onCancel, onDelete, onShowFolder, onRename }: Props = $props();
</script>

{#if items.length === 0}
  <div class="empty-state">
    <h3>Aktif indirme yok</h3>
    <p>Tamamlanan indirmeler temiz biçimde Arşiv sekmesine taşınır.</p>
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
