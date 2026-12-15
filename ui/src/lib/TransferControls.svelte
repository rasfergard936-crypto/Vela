<script lang="ts">
  import type { FormatProfile, SpeedProfile } from './types';

  interface Props {
    formatProfile: FormatProfile;
    speedProfile: SpeedProfile;
    maxBandwidthMbps: number | null;
    onFormatChange: (profile: FormatProfile) => void;
    onSettingsChange: (speed: SpeedProfile, maxMbps: number | null) => void;
  }

  let {
    formatProfile,
    speedProfile,
    maxBandwidthMbps,
    onFormatChange,
    onSettingsChange
  }: Props = $props();

  function handleFormat(e: Event) {
    const val = (e.currentTarget as HTMLSelectElement).value as FormatProfile;
    onFormatChange(val);
  }

  function handleSpeed(e: Event) {
    const val = (e.currentTarget as HTMLSelectElement).value as SpeedProfile;
    onSettingsChange(val, maxBandwidthMbps);
  }

  function handleBandwidth(e: Event) {
    const raw = (e.currentTarget as HTMLSelectElement).value;
    const parsed = raw === '' ? null : Number(raw);
    onSettingsChange(speedProfile, parsed);
  }
</script>

<section class="controls-bar">
  <label class="control-item">
    <span>Format</span>
    <select value={formatProfile} onchange={handleFormat}>
      <option value="mp4_universal">MP4 (Evrensel)</option>
      <option value="mkv_original">MKV (Orijinal)</option>
      <option value="audio_m4a">Ses (M4A)</option>
      <option value="audio_mp3">Ses (MP3)</option>
    </select>
  </label>

  <label class="control-item">
    <span>Hız Profili</span>
    <select value={speedProfile} onchange={handleSpeed}>
      <option value="smart">Akıllı (Önerilen)</option>
      <option value="fast">Hızlı</option>
      <option value="gentle">Nazik</option>
    </select>
  </label>

  <label class="control-item">
    <span>Hız Limiti</span>
    <select value={maxBandwidthMbps === null ? '' : String(maxBandwidthMbps)} onchange={handleBandwidth}>
      <option value="">Sınırsız</option>
      <option value="2">2 MB/s</option>
      <option value="5">5 MB/s</option>
      <option value="10">10 MB/s</option>
      <option value="25">25 MB/s</option>
    </select>
  </label>
</section>
