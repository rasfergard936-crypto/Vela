import type { UnlistenFn } from '@tauri-apps/api/event';
import { consumeBridgeInbox, onBridgeBatch } from './ipc';
import type { BridgeConsumeBatchDto } from './types';

export function hasBridgeBatchItems(batch: BridgeConsumeBatchDto): boolean {
  return (
    batch.ready_items.length > 0 ||
    batch.started_jobs.length > 0 ||
    batch.drm_warnings.length > 0 ||
    batch.errors.length > 0
  );
}

export async function initBridgeInbox(
  onBatch: (batch: BridgeConsumeBatchDto) => void
): Promise<UnlistenFn> {
  const unlisten = await onBridgeBatch((batch) => {
    if (hasBridgeBatchItems(batch)) {
      onBatch(batch);
    }
  });

  try {
    const initial = await consumeBridgeInbox();
    if (hasBridgeBatchItems(initial)) {
      onBatch(initial);
    }
  } catch {
    // ignore initial inbox drain error
  }

  return unlisten;
}
