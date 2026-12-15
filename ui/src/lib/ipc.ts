import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  FormatProfile,
  JobProgressEvent,
  JobSummaryDto,
  ResolvedMediaDto,
  ToolInstallProgressDto,
  ToolStatusDto,
  TransferSettingsDto
} from './types';

export function getToolStatus(): Promise<ToolStatusDto> {
  return invoke<ToolStatusDto>('get_tool_status');
}

export function ensureToolsInstalled(): Promise<ToolStatusDto> {
  return invoke<ToolStatusDto>('ensure_tools_installed');
}

export function getTransferSettings(): Promise<TransferSettingsDto> {
  return invoke<TransferSettingsDto>('get_transfer_settings');
}

export function updateTransferSettings(
  settings: TransferSettingsDto
): Promise<TransferSettingsDto> {
  return invoke<TransferSettingsDto>('update_transfer_settings', { settings });
}

export function resolveUrl(url: string, formatProfile: FormatProfile): Promise<ResolvedMediaDto> {
  return invoke<ResolvedMediaDto>('resolve_url', { url, formatProfile });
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
