<script lang="ts">
  import { formatDuration } from '../format';

  interface Props {
    thumbnailUrl: string | null;
    durationSec: number | null;
    alt: string;
  }

  let { thumbnailUrl, durationSec, alt }: Props = $props();
  let failed = $state(false);

  $effect(() => {
    void thumbnailUrl;
    failed = false;
  });
</script>

<div class="thumb-box">
  {#if thumbnailUrl && !failed}
    <img src={thumbnailUrl} {alt} loading="lazy" onerror={() => (failed = true)} />
  {:else}
    <div class="thumb-fallback" aria-hidden="true">
      <svg width="24" height="24" viewBox="0 0 24 24" fill="none">
        <rect x="3" y="5" width="18" height="14" rx="2.5" stroke="currentColor" stroke-width="1.5" />
        <path d="M10 9.5L15 12L10 14.5V9.5Z" fill="currentColor" />
      </svg>
    </div>
  {/if}

  {#if durationSec !== null && durationSec > 0}
    <span class="dur-badge tabular">{formatDuration(durationSec)}</span>
  {/if}
</div>

<style>
  .thumb-box {
    position: relative;
    width: 96px;
    height: 54px;
    border-radius: 7px;
    overflow: hidden;
    background: var(--bg-sidebar);
    border: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  img {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
  }

  .thumb-fallback {
    width: 100%;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--text-muted);
    background: var(--bg-drawer);
  }

  .dur-badge {
    position: absolute;
    right: 4px;
    bottom: 4px;
    font-size: 10.5px;
    font-weight: 600;
    line-height: 1.2;
    padding: 1px 5px;
    border-radius: 4px;
    background: rgba(11, 13, 18, 0.84);
    color: #f1f5f9;
  }
</style>
