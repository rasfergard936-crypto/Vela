import { isActiveState } from './format';
import type {
  ArchiveStatusFilter,
  FormatProfile,
  JobProgressEvent,
  JobSummaryDto,
  JobView,
  ResolvedMediaDto
} from './types';

export function createQueuedJobEvent(
  picked: ResolvedMediaDto,
  jobId: string
): JobProgressEvent {
  return {
    job_id: jobId,
    title: picked.sanitized_title || picked.title,
    format_profile: picked.format_profile,
    engine_kind: picked.engine_kind,
    thumbnail_url: picked.thumbnail_url,
    duration_sec: picked.duration_secs,
    summary: picked.summary,
    output_dir: picked.default_output_dir,
    state: 'queued',
    percent: 0,
    speed_bps: 0,
    eta_secs: null,
    video_done: 0,
    video_total: 0,
    audio_done: 0,
    audio_total: 0,
    rate_limit_hits: 0,
    downloaded_bytes: 0,
    total_bytes_est: null,
    output_path: null,
    error_message: null
  };
}

function fromSummary(job: JobSummaryDto, live?: JobProgressEvent): JobView {
  if (!live || job.state === 'completed') {
    return {
      id: job.id,
      delivery_warning: job.delivery_warning,
      delivery_pending: job.delivery_pending,
      delivery_review: job.delivery_review,
      title: job.title,
      source_url: job.source_url,
      thumbnail_url: job.thumbnail_url,
      output_dir: job.output_dir,
      output_path: job.output_path,
      format_profile: job.format_profile,
      engine_kind: job.engine_kind,
      state: job.state,
      percent: job.progress_pct,
      speed_bps: 0,
      eta_secs: null,
      video_done: job.video_done,
      video_total: job.video_total,
      audio_done: job.audio_done,
      audio_total: job.audio_total,
      rate_limit_hits: 0,
      downloaded_bytes: job.downloaded_bytes,
      total_bytes_est: job.total_bytes_est > 0 ? job.total_bytes_est : null,
      duration_sec: job.duration_sec,
      summary: '',
      error_message: job.error_message,
      created_at: job.created_at,
      updated_at: job.updated_at
    };
  }

  return {
    id: job.id,
    delivery_warning: live.delivery_warning ?? job.delivery_warning,
    delivery_pending: job.delivery_pending,
    delivery_review: job.delivery_review,
    title: live.title || job.title,
    source_url: job.source_url,
    thumbnail_url: live.thumbnail_url ?? job.thumbnail_url,
    output_dir: live.output_dir || job.output_dir,
    output_path: live.output_path ?? job.output_path,
    format_profile: live.format_profile,
    engine_kind: live.engine_kind,
    state: live.state,
    percent: live.percent,
    speed_bps: live.speed_bps,
    eta_secs: live.eta_secs,
    video_done: live.video_done || job.video_done,
    video_total: live.video_total || job.video_total,
    audio_done: live.audio_done || job.audio_done,
    audio_total: live.audio_total || job.audio_total,
    rate_limit_hits: live.rate_limit_hits,
    downloaded_bytes: live.downloaded_bytes,
    total_bytes_est:
      live.total_bytes_est ?? (job.total_bytes_est > 0 ? job.total_bytes_est : null),
    duration_sec: live.duration_sec ?? job.duration_sec,
    summary: live.summary,
    error_message: live.error_message ?? job.error_message,
    created_at: job.created_at,
    updated_at: job.updated_at
  };
}

function fromLiveOnly(live: JobProgressEvent): JobView {
  return {
    id: live.job_id,
    delivery_warning: live.delivery_warning,
    delivery_pending: false,
    delivery_review: false,
    title: live.title,
    source_url: '',
    thumbnail_url: live.thumbnail_url,
    output_dir: live.output_dir,
    output_path: live.output_path,
    format_profile: live.format_profile,
    engine_kind: live.engine_kind,
    state: live.state,
    percent: live.percent,
    speed_bps: live.speed_bps,
    eta_secs: live.eta_secs,
    video_done: live.video_done,
    video_total: live.video_total,
    audio_done: live.audio_done,
    audio_total: live.audio_total,
    rate_limit_hits: live.rate_limit_hits,
    downloaded_bytes: live.downloaded_bytes,
    total_bytes_est: live.total_bytes_est,
    duration_sec: live.duration_sec,
    summary: live.summary,
    error_message: live.error_message,
    created_at: Date.now(),
    updated_at: Date.now()
  };
}

export function mergeJobViews(
  jobs: JobSummaryDto[],
  liveMap: Record<string, JobProgressEvent>
): JobView[] {
  const seen = new Set<string>();
  const views: JobView[] = [];
  for (const job of jobs) {
    seen.add(job.id);
    views.push(fromSummary(job, liveMap[job.id]));
  }
  for (const [id, live] of Object.entries(liveMap)) {
    if (!seen.has(id)) {
      views.push(fromLiveOnly(live));
    }
  }
  return views;
}

export function partitionDownloads(views: JobView[]): JobView[] {
  return views.filter(
    (v) => isActiveState(v.state) || v.state === 'paused' || v.state === 'failed'
  );
}

export function filterArchive(
  views: JobView[],
  query: string,
  formatFilter: FormatProfile | 'all',
  statusFilter: ArchiveStatusFilter
): JobView[] {
  const q = query.trim().toLocaleLowerCase('tr-TR');
  return views.filter((v) => {
    const isArchiveCandidate =
      v.state === 'completed' || v.state === 'failed' || v.state === 'cancelled';
    if (!isArchiveCandidate) return false;
    if (statusFilter !== 'all' && v.state !== statusFilter) return false;
    if (formatFilter !== 'all' && v.format_profile !== formatFilter) return false;
    if (!q) return true;
    return (
      v.title.toLocaleLowerCase('tr-TR').includes(q) ||
      v.source_url.toLowerCase().includes(q) ||
      (v.output_path ?? '').toLocaleLowerCase('tr-TR').includes(q)
    );
  });
}

export function countActiveDownloads(views: JobView[]): number {
  let count = 0;
  for (const v of views) {
    if (isActiveState(v.state)) count += 1;
  }
  return count;
}

export function sumActiveSpeedBps(views: JobView[]): number {
  let total = 0;
  for (const v of views) {
    if (v.state === 'downloading' || v.state === 'rate_limited') {
      total += Math.max(0, v.speed_bps);
    }
  }
  return total;
}
