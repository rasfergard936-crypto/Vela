import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  AppSettingsDto,
  BridgeConsumeBatchDto,
  BridgeStatusDto,
  FormatProfile,
  JobProgressEvent,
  JobSummaryDto,
  MediaSelection,
  ResolvedMediaDto,
  ToolInstallProgressDto,
  ToolStatusDto,
  TransferSettingsDto,
  YtdlpUpdateProgressDto,
  YtdlpUpdateResultDto
} from './types';

export function getToolStatus(): Promise<ToolStatusDto> {
  return invoke<ToolStatusDto>('get_tool_status');
}

export function ensureToolsInstalled(): Promise<ToolStatusDto> {
  return invoke<ToolStatusDto>('ensure_tools_installed');
}

export function updateYtdlp(): Promise<YtdlpUpdateResultDto> {
  return invoke<YtdlpUpdateResultDto>('update_ytdlp');
}

export function getAppSettings(): Promise<AppSettingsDto> {
  return invoke<AppSettingsDto>('get_app_settings');
}

export function updateAppSettings(settings: AppSettingsDto): Promise<AppSettingsDto> {
  return invoke<AppSettingsDto>('update_app_settings', { settings });
}

export function pickDownloadDir(): Promise<string | null> {
  return invoke<string | null>('pick_download_dir');
}

export function openLogsFolder(): Promise<void> {
  return invoke<void>('open_logs_folder');
}

export function getTransferSettings(): Promise<TransferSettingsDto> {
  return invoke<TransferSettingsDto>('get_transfer_settings');
}

export function updateTransferSettings(
  settings: TransferSettingsDto
): Promise<TransferSettingsDto> {
  return invoke<TransferSettingsDto>('update_transfer_settings', { settings });
}

export function resolveUrl(
  url: string,
  formatProfile?: FormatProfile
): Promise<ResolvedMediaDto> {
  return invoke<ResolvedMediaDto>('resolve_url', { url, formatProfile });
}

export function updateResolvedSelection(
  token: string,
  selection: MediaSelection
): Promise<ResolvedMediaDto> {
  return invoke<ResolvedMediaDto>('update_resolved_selection', { token, selection });
}

export function renameResolvedMedia(
  token: string,
  newTitle: string
): Promise<ResolvedMediaDto> {
  return invoke<ResolvedMediaDto>('rename_resolved_media', { token, newTitle });
}

export function removeResolvedMedia(token: string): Promise<void> {
  return invoke<void>('remove_resolved_media', { token });
}

export function startDownload(token: string): Promise<string> {
  return invoke<string>('start_download', { token });
}

export function pauseDownload(jobId: string): Promise<void> {
  return invoke<void>('pause_download', { jobId });
}

export function resumeDownload(jobId: string): Promise<void> {
  return invoke<void>('resume_download', { jobId });
}

export function cancelDownload(jobId: string): Promise<void> {
  return invoke<void>('cancel_download', { jobId });
}

export function deleteJob(jobId: string): Promise<void> {
  return invoke<void>('delete_job', { jobId });
}

export function renameJobTitle(jobId: string, newTitle: string): Promise<JobSummaryDto> {
  return invoke<JobSummaryDto>('rename_job_title', { jobId, newTitle });
}

export function showInFolder(path: string): Promise<void> {
  return invoke<void>('show_in_folder', { path });
}

export function listRecentJobs(): Promise<JobSummaryDto[]> {
  return invoke<JobSummaryDto[]>('list_recent_jobs');
}

export function onJobProgress(
  handler: (event: JobProgressEvent) => void
): Promise<UnlistenFn> {
  return listen<JobProgressEvent>('vela://job-progress', (e) => handler(e.payload));
}

export function onToolInstallProgress(
  handler: (event: ToolInstallProgressDto) => void
): Promise<UnlistenFn> {
  return listen<ToolInstallProgressDto>('vela://tool-progress', (e) => handler(e.payload));
}

export function onYtdlpUpdateProgress(
  handler: (event: YtdlpUpdateProgressDto) => void
): Promise<UnlistenFn> {
  return listen<YtdlpUpdateProgressDto>('vela://ytdlp-update-progress', (e) =>
    handler(e.payload)
  );
}

export function getBridgeStatus(): Promise<BridgeStatusDto> {
  return invoke<BridgeStatusDto>('get_bridge_status');
}

export function registerBridgeHost(extensionId: string): Promise<BridgeStatusDto> {
  return invoke<BridgeStatusDto>('register_bridge_host', { extensionId });
}

export function unregisterBridgeHost(): Promise<BridgeStatusDto> {
  return invoke<BridgeStatusDto>('unregister_bridge_host');
}

export function openExtensionFolder(): Promise<void> {
  return invoke<void>('open_extension_folder');
}

export function consumeBridgeInbox(): Promise<BridgeConsumeBatchDto> {
  return invoke<BridgeConsumeBatchDto>('consume_bridge_inbox');
}

export function onBridgeBatch(
  handler: (batch: BridgeConsumeBatchDto) => void
): Promise<UnlistenFn> {
  return listen<BridgeConsumeBatchDto>('vela://bridge-batch', (e) => handler(e.payload));
}
