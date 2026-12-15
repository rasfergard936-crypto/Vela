import type { FormatProfile } from './types';

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB'];
  let val = bytes;
  let idx = 0;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  const decimals = idx >= 2 ? 1 : 0;
  return `${val.toFixed(decimals)} ${units[idx]}`;
}

export function formatBytesProgress(downloaded: number, totalEst: number | null): string {
  if (totalEst === null || !Number.isFinite(totalEst) || totalEst <= 0) {
    return formatBytes(downloaded);
  }
  const units = ['B', 'KB', 'MB', 'GB'];
  const refVal = Math.max(downloaded, totalEst);
  let idx = 0;
  let divisor = 1;
  while (refVal / divisor >= 1024 && idx < units.length - 1) {
    divisor *= 1024;
    idx += 1;
  }
  const decimals = idx >= 2 ? 1 : 0;
  const cleanDl = Math.max(0, Number.isFinite(downloaded) ? downloaded : 0);
  return `${(cleanDl / divisor).toFixed(decimals)} / ${(totalEst / divisor).toFixed(decimals)} ${units[idx]}`;
}

export function formatSpeed(bps: number): string {
  if (!Number.isFinite(bps) || bps <= 0) return '0.0 MB/s';
  if (bps < 1024 * 1024) {
    return `${Math.max(1, Math.round(bps / 1024))} KB/s`;
  }
  return `${(bps / (1024 * 1024)).toFixed(1)} MB/s`;
}

export function formatDuration(seconds: number | null): string {
  if (seconds === null || !Number.isFinite(seconds) || seconds <= 0) return '--:--';
  const total = Math.floor(seconds);
  const hrs = Math.floor(total / 3600);
  const mins = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  const pad = (n: number) => String(n).padStart(2, '0');
  return hrs > 0 ? `${hrs}:${pad(mins)}:${pad(secs)}` : `${pad(mins)}:${pad(secs)}`;
}

export function stateLabel(state: string): string {
  switch (state) {
    case 'queued':
      return 'Sırada';
    case 'resolving':
      return 'Çözümleniyor';
    case 'downloading':
      return 'İndiriliyor';
    case 'rate_limited':
      return 'Nefes Alıyor';
    case 'paused':
      return 'Duraklatıldı';
    case 'muxing':
      return 'Birleştiriliyor';
    case 'verifying':
      return 'Doğrulanıyor';
    case 'completed':
      return 'Tamamlandı';
    case 'failed':
      return 'Hata';
    case 'cancelled':
      return 'İptal Edildi';
    default:
      return state;
  }
}

export function isActiveState(state: string): boolean {
  return (
    state === 'queued' ||
    state === 'resolving' ||
    state === 'downloading' ||
    state === 'rate_limited' ||
    state === 'muxing' ||
    state === 'verifying'
  );
}

export function formatProfileLabel(profile: FormatProfile): string {
  switch (profile) {
    case 'mp4_universal':
      return 'MP4 (Evrensel)';
    case 'mkv_original':
      return 'MKV (Orijinal)';
    case 'audio_m4a':
      return 'Ses (M4A)';
    case 'audio_mp3':
      return 'Ses (MP3)';
  }
}
