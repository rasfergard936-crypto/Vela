<script lang="ts">
  import type {
    FormatProfile,
    MediaSelection,
    ResolvedMediaDto,
    SubtitleDeliveryMode
  } from '../types';

  interface Props {
    item: ResolvedMediaDto;
    busy?: boolean;
    onChange: (next: MediaSelection) => void;
  }

  let { item, busy = false, onChange }: Props = $props();

  const isAudioOnly = $derived(
    item.selection.format_profile === 'audio_m4a' || item.selection.format_profile === 'audio_mp3'
  );
  const manualSubs = $derived(item.available_subtitles.filter((s) => !s.is_auto));
  const autoSubs = $derived(item.available_subtitles.filter((s) => s.is_auto));
  const selectedSubOptions = $derived(
    item.selection.subtitle_ids
      .map((id) => item.available_subtitles.find((s) => s.id === id))
      .filter((s): s is NonNullable<typeof s> => Boolean(s))
  );

  function update(patch: Partial<MediaSelection>) {
    onChange({ ...item.selection, ...patch });
  }

  function handleAddSubtitle(e: Event) {
    const sel = e.currentTarget as HTMLSelectElement;
    const id = sel.value;
    sel.value = '';
    if (!id || item.selection.subtitle_ids.includes(id)) return;
    update({ subtitle_ids: [...item.selection.subtitle_ids, id] });
  }

  function removeSubtitle(id: string) {
    update({ subtitle_ids: item.selection.subtitle_ids.filter((s) => s !== id) });
  }
</script>

<div class="track-row" class:busy>
  <select
    class="track-select"
    value={item.selection.format_profile}
    disabled={busy}
    aria-label="Çıktı formatı"
    onchange={(e) => {
      const nextProfile = (e.currentTarget as HTMLSelectElement).value as FormatProfile;
      update({
        format_profile: nextProfile,
        quality_id:
          nextProfile === 'audio_m4a' || nextProfile === 'audio_mp3'
            ? null
            : item.selection.quality_id
      });
    }}
  >
    <option value="mp4_universal">MP4 (Evrensel)</option>
    <option value="mkv_original">MKV (Orijinal)</option>
    <option value="audio_m4a">Ses (M4A)</option>
    <option value="audio_mp3">Ses (MP3)</option>
  </select>

  {#if !isAudioOnly}
    {#if item.available_qualities.length > 0}
      <select
        class="track-select"
        value={item.selection.quality_id ?? ''}
        disabled={busy}
        aria-label="Video kalitesi"
        onchange={(e) => {
          const val = (e.currentTarget as HTMLSelectElement).value;
          update({ quality_id: val || null });
        }}
      >
        <option value="">En İyi (Otomatik)</option>
        {#each item.available_qualities as q (q.id)}
          <option value={q.id}>
            {q.label}{q.detail ? ` · ${q.detail}` : ''}
          </option>
        {/each}
      </select>
    {:else}
      <span class="track-muted">Tek Akış</span>
    {/if}
  {/if}

  {#if item.available_audio_tracks.length > 0}
    <select
      class="track-select"
      value={item.selection.audio_track_id ?? ''}
      disabled={busy}
      aria-label="Ses kanalı"
      onchange={(e) => {
        const val = (e.currentTarget as HTMLSelectElement).value;
        update({ audio_track_id: val || null });
      }}
    >
      {#each item.available_audio_tracks as a (a.id)}
        <option value={a.id}>{a.label}</option>
      {/each}
    </select>
  {/if}

  {#if item.available_subtitles.length > 0}
    <select
      class="track-select"
      value=""
      disabled={busy}
      aria-label="Altyazı ekle"
      onchange={handleAddSubtitle}
    >
      <option value="">+ Altyazı ({item.available_subtitles.length})</option>
      {#if manualSubs.length > 0}
        <optgroup label="Manuel Altyazılar">
          {#each manualSubs as s (s.id)}
            <option value={s.id} disabled={item.selection.subtitle_ids.includes(s.id)}>
              {s.label}
            </option>
          {/each}
        </optgroup>
      {/if}
      {#if autoSubs.length > 0}
        <optgroup label="Otomatik Altyazılar">
          {#each autoSubs as s (s.id)}
            <option value={s.id} disabled={item.selection.subtitle_ids.includes(s.id)}>
              {s.label}
            </option>
          {/each}
        </optgroup>
      {/if}
    </select>
  {:else}
    <span class="track-muted">Altyazı yok</span>
  {/if}

  {#if selectedSubOptions.length > 0}
    <div class="sub-chips">
      {#each selectedSubOptions as s (s.id)}
        <span class="sub-chip">
          <span>{s.label}</span>
          <button
            type="button"
            class="chip-x"
            disabled={busy}
            aria-label={`${s.label} altyazısını kaldır`}
            onclick={() => removeSubtitle(s.id)}
          >
            ✕
          </button>
        </span>
      {/each}
      <select
        class="track-select delivery-select"
        value={item.selection.subtitle_delivery}
        disabled={busy}
        aria-label="Altyazı kayıt şekli"
        onchange={(e) =>
          update({
            subtitle_delivery: (e.currentTarget as HTMLSelectElement).value as SubtitleDeliveryMode
          })}
      >
        <option value="embed">Gömülü</option>
        <option value="sidecar">Harici (.srt)</option>
        <option value="both">Gömülü + .srt</option>
      </select>
    </div>
  {/if}
</div>

<style>
  .track-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin-top: 10px;
    padding-top: 9px;
    border-top: 1px solid var(--border-subtle);
  }

  .track-row.busy {
    opacity: 0.65;
  }

  .track-select {
    background: var(--bg-input);
    color: var(--text-primary);
    border: 1px solid var(--border-subtle);
    border-radius: 7px;
    padding: 5px 8px;
    font-size: 11.5px;
    max-width: 210px;
    outline: none;
  }

  .track-select:focus {
    border-color: var(--accent);
  }

  .delivery-select {
    max-width: 120px;
  }

  .track-muted {
    font-size: 11px;
    color: var(--text-muted);
    padding: 0 4px;
  }

  .sub-chips {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
  }

  .sub-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 3px 7px;
    border-radius: 999px;
    background: var(--accent-soft, rgba(59, 130, 246, 0.14));
    border: 1px solid var(--border-strong);
    color: var(--text-primary);
    font-size: 11px;
  }

  .chip-x {
    border: none;
    background: transparent;
    color: var(--text-secondary);
    padding: 0 1px;
    font-size: 10px;
    line-height: 1;
    cursor: pointer;
  }

  .chip-x:hover {
    color: var(--text-primary);
  }
</style>
