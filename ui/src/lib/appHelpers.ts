import type {
  ActiveTab,
  AppSettingsDto,
  JobProgressEvent,
  JobSummaryDto
} from './types';

export const DEFAULT_APP_SETTINGS: AppSettingsDto = {
  download_dir: '',
  default_format_profile: 'mp4_universal',
  speed_profile: 'smart',
  max_bandwidth_mbps: null,
  theme: 'obsidian',
  notifications_enabled: true,
  audio_preference: 'original',
  default_subtitle_lang: null,
  subtitle_delivery: 'embed'
};

export function applyThemeAttribute(theme: AppSettingsDto['theme']): void {
  document.documentElement.setAttribute('data-theme', theme);
}

export function isTerminalJobState(state: string): boolean {
  return state === 'completed' || state === 'failed' || state === 'cancelled';
}

export function omitLiveKey(
  liveMap: Record<string, JobProgressEvent>,
  jobId: string
): Record<string, JobProgressEvent> {
  if (!(jobId in liveMap)) return liveMap;
  const next = { ...liveMap };
  delete next[jobId];
  return next;
}

export function pruneTerminalLiveEntries(
  liveMap: Record<string, JobProgressEvent>,
  jobs: JobSummaryDto[]
): Record<string, JobProgressEvent> {
  const byId = new Map(jobs.map((j) => [j.id, j]));
  let changed = false;
  const next: Record<string, JobProgressEvent> = {};
  for (const [id, ev] of Object.entries(liveMap)) {
    const persisted = byId.get(id);
    if (persisted && isTerminalJobState(ev.state) && persisted.state === ev.state) {
      changed = true;
      continue;
    }
    next[id] = ev;
  }
  return changed ? next : liveMap;
}

export function chooseInitialTab(
  downloadsCount: number,
  readyCount: number,
  archiveCompletedCount: number
): ActiveTab {
  if (downloadsCount > 0) return 'downloads';
  if (readyCount > 0) return 'ready';
  if (archiveCompletedCount > 0) return 'archive';
  return 'ready';
}
