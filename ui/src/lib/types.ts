export type EngineKind = 'native_hls' | 'native_dash' | 'native_direct' | 'ytdlp_fallback';

export type FormatProfile = 'mp4_universal' | 'mkv_original' | 'audio_m4a' | 'audio_mp3';

export type SpeedProfile = 'smart' | 'fast' | 'gentle';

export type ThemeMode = 'obsidian' | 'paper';

export type ActiveTab = 'ready' | 'downloads' | 'archive';

export type ArchiveStatusFilter = 'completed' | 'failed' | 'cancelled' | 'all';

export type AudioTrackRole = 'original' | 'default' | 'dub' | 'auto_dub' | 'descriptive';

export type AudioLanguagePreference = 'original' | 'turkish' | 'english';

export type SubtitleDeliveryMode = 'embed' | 'sidecar' | 'both';

export interface VideoQualityOption {
  id: string;
  label: string;
  detail: string;
  height: number;
  fps: number | null;
  codec: string | null;
  estimated_bytes: number | null;
  requires_mkv: boolean;
}

export interface AudioTrackOption {
  id: string;
  label: string;
  language: string | null;
  role: AudioTrackRole;
  is_original: boolean;
  is_default: boolean;
  channels: number | null;
}

export interface SubtitleTrackOption {
  id: string;
  label: string;
  language: string;
  iso639_2: string;
  is_auto: boolean;
  is_forced: boolean;
  format: string;
}

export interface MediaSelection {
  format_profile: FormatProfile;
  quality_id: string | null;
  audio_track_id: string | null;
  subtitle_ids: string[];
  subtitle_delivery: SubtitleDeliveryMode;
}

export interface AppSettingsDto {
  download_dir: string;
  default_format_profile: FormatProfile;
  speed_profile: SpeedProfile;
  max_bandwidth_mbps: number | null;
  theme: ThemeMode;
  notifications_enabled: boolean;
  audio_preference: AudioLanguagePreference;
  default_subtitle_lang: string | null;
  subtitle_delivery: SubtitleDeliveryMode;
}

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

export interface YtdlpUpdateProgressDto {
  stage: string;
  message: string;
  done: boolean;
}

export interface YtdlpUpdateResultDto {
  updated: boolean;
  already_up_to_date: boolean;
  previous_version: string | null;
  current_version: string | null;
  summary: string;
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
  available_qualities: VideoQualityOption[];
  available_audio_tracks: AudioTrackOption[];
  available_subtitles: SubtitleTrackOption[];
  selection: MediaSelection;
}

export interface JobProgressEvent {
  delivery_warning?: string;
  job_id: string;
  title: string;
  format_profile: FormatProfile;
  engine_kind: EngineKind;
  thumbnail_url: string | null;
  duration_sec: number | null;
  summary: string;
  output_dir: string;
  state: string;
  percent: number;
  speed_bps: number;
  eta_secs: number | null;
  video_done: number;
  video_total: number;
  audio_done: number;
  audio_total: number;
  rate_limit_hits: number;
  downloaded_bytes: number;
  total_bytes_est: number | null;
  output_path: string | null;
  error_message: string | null;
}

export interface JobSummaryDto {
  delivery_warning?: string | null;
  delivery_pending: boolean;
  delivery_review: boolean;
  id: string;
  title: string;
  source_url: string;
  thumbnail_url: string | null;
  output_dir: string;
  format_profile: FormatProfile;
  engine_kind: EngineKind;
  state: string;
  progress_pct: number;
  downloaded_bytes: number;
  total_bytes_est: number;
  output_path: string | null;
  error_message: string | null;
  duration_sec: number | null;
  created_at: number;
  updated_at: number;
  video_done: number;
  video_total: number;
  audio_done: number;
  audio_total: number;
}

export interface JobView {
  delivery_warning?: string | null;
  delivery_pending: boolean;
  delivery_review: boolean;
  id: string;
  title: string;
  source_url: string;
  thumbnail_url: string | null;
  output_dir: string;
  output_path: string | null;
  format_profile: FormatProfile;
  engine_kind: EngineKind;
  state: string;
  percent: number;
  speed_bps: number;
  eta_secs: number | null;
  video_done: number;
  video_total: number;
  audio_done: number;
  audio_total: number;
  rate_limit_hits: number;
  downloaded_bytes: number;
  total_bytes_est: number | null;
  duration_sec: number | null;
  summary: string;
  error_message: string | null;
  created_at: number;
  updated_at: number;
}

export interface BridgeStatusDto {
  registered: boolean;
  chrome_registered: boolean;
  edge_registered: boolean;
  bridge_exe_found: boolean;
  bridge_exe_name: string;
  bridge_exe_path: string | null;
  manifest_path: string;
  extension_ids: string[];
  extension_dir: string | null;
}

export interface BridgeDrmWarningDto {
  title: string;
  source_url: string;
  reason: string;
}

export interface BridgeConsumeBatchDto {
  ready_items: ResolvedMediaDto[];
  started_jobs: JobProgressEvent[];
  drm_warnings: BridgeDrmWarningDto[];
  errors: string[];
}
