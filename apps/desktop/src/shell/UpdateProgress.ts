import type { UpdateProgress } from "nsh/updater";

export function downloadProgress(progress: UpdateProgress | null) {
  if (!progress || !Number.isFinite(progress.received) || progress.received <= 0) {
    return { received: null, total: null, percent: 0 };
  }
  const received = progress.received;
  const total = progress.total ?? null;
  if (total === null || !Number.isFinite(total) || total <= 0) {
    return { received, total: null, percent: 0 };
  }
  const percent = received >= total ? 100 : Math.min(99, Math.round((received / total) * 100));
  return { received, total, percent };
}
