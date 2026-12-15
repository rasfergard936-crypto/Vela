export type EngineKind = 'native_hls' | 'native_dash' | 'native_direct' | 'ytdlp_fallback';

export type FormatProfile = 'mp4_universal' | 'mkv_original' | 'audio_m4a' | 'audio_mp3';

export type SpeedProfile = 'smart' | 'fast' | 'gentle';

export interface TransferSettingsDto {
  speed_profile: SpeedProfile;
  max_bandwidth_mbps: number | null;
}

export interface ToolStatusDto {
  bin_dir: string;
  yt_dlp_ready: boolean;
  ffmpeg_ready: boolean;
  ffprobe_ready: boolean;
  all_ready: boolean;
}

export interface ToolInstallProgressDto {
  step: string;
  percent: number;
  done: boolean;
}

export interface ResolvedMediaDto {
  token: string;
  source_url: string;
  title: string;
  sanitized_title: string;
  duration_secs: number | null;
  thumbnail_url: string | null;
  summary: string;
  container: string;
  format_profile: FormatProfile;
  engine_kind: EngineKind;
  default_output_dir: string;
}

export interface JobProgressEvent {
  job_id: string;
  title: string;
  engine_kind: EngineKind;
  state: string;
  percent: number;
  speed_bps: number;
  video_done: number;
  video_total: number;
  audio_done: number;
  audio_total: number;
  downloaded_bytes: number;
  total_bytes_est: number | null;
  output_path: string | null;
  error_message: string | null;
}

export interface JobSummaryDto {
  id: string;
  title: string;
  source_url: string;
  format_profile: FormatProfile;
  engine_kind: EngineKind;
  state: string;
  progress_pct: number;
  downloaded_bytes: number;
  total_bytes_est: number;
  output_path: string | null;
  error_message: string | null;
  duration_sec: number | null;
}
