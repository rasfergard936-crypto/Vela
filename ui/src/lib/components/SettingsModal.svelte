<script lang="ts">
  import type {
    AppSettingsDto,
    FormatProfile,
    SpeedProfile,
    ThemeMode,
    YtdlpUpdateProgressDto,
    YtdlpUpdateResultDto
  } from '../types';
  import SettingsBridgeSection from './SettingsBridgeSection.svelte';
  import SettingsMediaSection from './SettingsMediaSection.svelte';
  import SettingsToolsSection from './SettingsToolsSection.svelte';

  interface Props {
    open: boolean;
    settings: AppSettingsDto;
    ytdlpReady: boolean;
    updatingYtdlp: boolean;
    ytdlpProgress: YtdlpUpdateProgressDto | null;
    ytdlpResult: YtdlpUpdateResultDto | null;
    ytdlpError: string | null;
    onClose: () => void;
    onSave: (next: AppSettingsDto) => Promise<void>;
    onPickDir: () => Promise<string | null>;
    onUpdateYtdlp: () => Promise<void>;
    onOpenLogs: () => Promise<void>;
  }

  let {
    open,
    settings,
    ytdlpReady,
    updatingYtdlp,
    ytdlpProgress,
    ytdlpResult,
    ytdlpError,
    onClose,
    onSave,
    onPickDir,
    onUpdateYtdlp,
    onOpenLogs
  }: Props = $props();

  let draft = $state<AppSettingsDto>({
    download_dir: '',
    default_format_profile: 'mp4_universal',
    speed_profile: 'smart',
    max_bandwidth_mbps: null,
    theme: 'obsidian',
    notifications_enabled: true,
    audio_preference: 'original',
    default_subtitle_lang: null,
    subtitle_delivery: 'embed'
  });
  let saving = $state(false);
  let saveError = $state<string | null>(null);

  $effect(() => {
    if (open) {
      draft = { ...settings };
      saveError = null;
    }
  });

  async function commitDraft(patch: Partial<AppSettingsDto>) {
    if (saving) return;
    const prev = { ...draft };
    const next = { ...draft, ...patch };
    draft = next;
    saving = true;
    saveError = null;
    try {
      await onSave(next);
    } catch (err) {
      draft = prev;
      saveError = String(err);
    } finally {
      saving = false;
    }
  }

  async function handleBrowseDir() {
    saveError = null;
    try {
      const picked = await onPickDir();
      if (picked) {
        await commitDraft({ download_dir: picked });
      }
    } catch (err) {
      saveError = String(err);
    }
  }

  function handleWindowKeydown(e: KeyboardEvent) {
    if (open && e.key === 'Escape') {
      e.preventDefault();
      onClose();
    }
  }
</script>

<svelte:window onkeydown={handleWindowKeydown} />

{#if open}
  <div class="overlay">
    <button
      type="button"
      class="backdrop"
      aria-label="Ayarları kapat"
      onclick={onClose}
    ></button>

    <div class="modal" role="dialog" aria-modal="true" aria-labelledby="settings-title">
      <header class="modal-head">
        <div>
          <h2 id="settings-title">Ayarlar</h2>
          <p>İndirme, hız profili, görünüm ve araç yönetimi</p>
        </div>
        <button type="button" class="icon-btn" onclick={onClose} aria-label="Kapat">✕</button>
      </header>

      <div class="modal-body">
        {#if saveError}
          <div class="banner-error">{saveError}</div>
        {/if}

        <div class="field">
          <label class="field-label" for="dl-dir-input">İndirme Klasörü</label>
          <div class="dir-row">
            <input
              id="dl-dir-input"
              class="text-input mono"
              type="text"
              bind:value={draft.download_dir}
              onblur={() => {
                if (draft.download_dir !== settings.download_dir) {
                  void commitDraft({ download_dir: draft.download_dir });
                }
              }}
            />
            <button type="button" class="btn ghost small" disabled={saving} onclick={handleBrowseDir}>
              Gözat...
            </button>
          </div>
        </div>

        <div class="two-col">
          <div class="field">
            <label class="field-label" for="fmt-default">Varsayılan Format</label>
            <select
              id="fmt-default"
              class="select-input"
              value={draft.default_format_profile}
              onchange={(e) =>
                void commitDraft({
                  default_format_profile: (e.currentTarget as HTMLSelectElement)
                    .value as FormatProfile
                })}
            >
              <option value="mp4_universal">MP4 (Evrensel)</option>
              <option value="mkv_original">MKV (Orijinal)</option>
              <option value="audio_m4a">Ses (M4A)</option>
              <option value="audio_mp3">Ses (MP3)</option>
            </select>
          </div>

          <div class="field">
            <label class="field-label" for="bw-limit">Genel Hız Limiti</label>
            <select
              id="bw-limit"
              class="select-input"
              value={draft.max_bandwidth_mbps === null ? '' : String(draft.max_bandwidth_mbps)}
              onchange={(e) => {
                const raw = (e.currentTarget as HTMLSelectElement).value;
                void commitDraft({ max_bandwidth_mbps: raw === '' ? null : Number(raw) });
              }}
            >
              <option value="">Sınırsız</option>
              <option value="2">2 MB/s</option>
              <option value="5">5 MB/s</option>
              <option value="10">10 MB/s</option>
            </select>
          </div>
        </div>

        <SettingsMediaSection {draft} onPatch={(patch) => void commitDraft(patch)} />

        <div class="field">
          <span class="field-label">Hız Profili</span>
          <div class="segmented">
            {#each [
              ['smart', 'Akıllı (Önerilen)'],
              ['fast', 'Hızlı'],
              ['gentle', 'Nazik (Sıkı Siteler)']
            ] as [val, label]}
              <button
                type="button"
                class="seg-btn"
                class:active={draft.speed_profile === val}
                onclick={() => void commitDraft({ speed_profile: val as SpeedProfile })}
              >
                {label}
              </button>
            {/each}
          </div>
        </div>

        <div class="field">
          <span class="field-label">Tema</span>
          <div class="segmented">
            <button
              type="button"
              class="seg-btn"
              class:active={draft.theme === 'obsidian'}
              onclick={() => void commitDraft({ theme: 'obsidian' as ThemeMode })}
            >
              Obsidian Studio (Koyu)
            </button>
            <button
              type="button"
              class="seg-btn"
              class:active={draft.theme === 'paper'}
              onclick={() => void commitDraft({ theme: 'paper' as ThemeMode })}
            >
              Paper Studio (Açık)
            </button>
          </div>
        </div>

        <label class="toggle-row">
          <span>
            <strong>Masaüstü Bildirimleri</strong>
            <small>Pencere arka plandayken tamamlanan veya hatalı indirmelerde toast bildirimi göster</small>
          </span>
          <input
            type="checkbox"
            checked={draft.notifications_enabled}
            onchange={(e) =>
              void commitDraft({
                notifications_enabled: (e.currentTarget as HTMLInputElement).checked
              })}
          />
        </label>

        <SettingsBridgeSection {open} />

        <SettingsToolsSection
          {ytdlpReady}
          {updatingYtdlp}
          {ytdlpProgress}
          {ytdlpResult}
          {ytdlpError}
          {onUpdateYtdlp}
          {onOpenLogs}
        />
      </div>
    </div>
  </div>
{/if}
