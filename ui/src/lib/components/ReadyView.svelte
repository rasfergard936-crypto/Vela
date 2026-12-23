<script lang="ts">
  import type { MediaSelection, ResolvedMediaDto } from '../types';
  import ReadyCard from './ReadyCard.svelte';

  interface Props {
    items: ResolvedMediaDto[];
    onStart: (token: string) => void;
    onRemove: (token: string) => void;
    onRename: (token: string, newTitle: string) => Promise<void>;
    onUpdateSelection: (token: string, selection: MediaSelection) => Promise<void>;
  }

  let { items, onStart, onRemove, onRename, onUpdateSelection }: Props = $props();
</script>

{#if items.length === 0}
  <div class="empty-state">
    <h3>Çözümlenmiş medya yok</h3>
    <p>Üstteki çubuğa video veya .m3u8 / .mpd / .mp4 bağlantısı yapıştırıp Enter'a basın.</p>
  </div>
{:else}
  <div class="cards-stack">
    {#each items as item (item.token)}
      <ReadyCard {item} {onStart} {onRemove} {onRename} {onUpdateSelection} />
    {/each}
  </div>
{/if}
