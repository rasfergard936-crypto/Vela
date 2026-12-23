<script lang="ts">
  import type {
    AppSettingsDto,
    AudioLanguagePreference,
    SubtitleDeliveryMode
  } from '../types';

  interface Props {
    draft: AppSettingsDto;
    onPatch: (patch: Partial<AppSettingsDto>) => void;
  }

  let { draft, onPatch }: Props = $props();
</script>

<div class="media-defaults">
  <div class="field">
    <label class="field-label" for="audio-pref-select">Varsayılan Ses Kanalı</label>
    <select
      id="audio-pref-select"
      class="select-input"
      value={draft.audio_preference}
      onchange={(e) =>
        onPatch({
          audio_preference: (e.currentTarget as HTMLSelectElement)
            .value as AudioLanguagePreference
        })}
    >
      <option value="original">Orijinal Ses (Önerilen)</option>
      <option value="turkish">Türkçe (Varsa)</option>
      <option value="english">İngilizce (Varsa)</option>
    </select>
  </div>

  <div class="two-col">
    <div class="field">
      <label class="field-label" for="sub-lang-select">Varsayılan Altyazı</label>
      <select
        id="sub-lang-select"
        class="select-input"
        value={draft.default_subtitle_lang ?? ''}
        onchange={(e) => {
          const val = (e.currentTarget as HTMLSelectElement).value;
          onPatch({ default_subtitle_lang: val === '' ? null : val });
        }}
      >
        <option value="">Kapalı</option>
        <option value="tr">Türkçe</option>
        <option value="en">İngilizce</option>
        <option value="original">Orijinal Dil</option>
      </select>
    </div>

    <div class="field">
      <label class="field-label" for="sub-delivery-select">Altyazı Kayıt Şekli</label>
      <select
        id="sub-delivery-select"
        class="select-input"
        value={draft.subtitle_delivery}
        onchange={(e) =>
          onPatch({
            subtitle_delivery: (e.currentTarget as HTMLSelectElement).value as SubtitleDeliveryMode
          })}
      >
        <option value="embed">Videoya Göm (Önerilen)</option>
        <option value="sidecar">Harici (.srt)</option>
        <option value="both">İkisi Birden</option>
      </select>
    </div>
  </div>
</div>

<style>
  .media-defaults {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
</style>
