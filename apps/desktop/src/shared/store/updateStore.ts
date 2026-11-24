import { useSyncExternalStore } from "react";
import {
  checkForUpdate,
  hasNativeAppLifecycle,
  type AppUpdate,
  type UpdateProgress,
} from "../native/appLifecycle";

export type UpdateSnapshot = {
  availableVersion: string | null;
  /** Release notes of `availableVersion`, in Markdown. */
  notes: string;
  checking: boolean;
  installing: boolean;
  /** Whether the dialog that asks to install `availableVersion` is open. */
  dialogOpen: boolean;
  /** How far the download has got while installing; null once the download is finished. */
  progress: Exclude<UpdateProgress, null> | null;
  /** Why the last install attempt failed. */
  error: string | null;
};

// The updater reports every chunk; the dialog does not need to redraw that often.
const PROGRESS_INTERVAL_MS = 100;

let snapshot: UpdateSnapshot = {
  availableVersion: null,
  notes: "",
  checking: false,
  installing: false,
  dialogOpen: false,
  progress: null,
  error: null,
};
let availableUpdate: AppUpdate | null = null;
let pendingCheck: Promise<string | null> | null = null;
let pendingProgress: Exclude<UpdateProgress, null> | null = null;
let progressTimer: ReturnType<typeof window.setTimeout> | null = null;
const listeners = new Set<() => void>();

function update(patch: Partial<UpdateSnapshot>) {
  snapshot = { ...snapshot, ...patch };
  listeners.forEach((listener) => listener());
}

async function replaceAvailableUpdate(next: AppUpdate | null) {
  const previous = availableUpdate;
  availableUpdate = next;
  update({
    availableVersion: next?.version ?? null,
    notes: next?.notes ?? "",
    dialogOpen: next ? snapshot.dialogOpen : false,
  });
  if (previous && previous !== next) await previous.close();
}

function reportProgress(progress: UpdateProgress) {
  if (progressTimer !== null) {
    window.clearTimeout(progressTimer);
    progressTimer = null;
  }
  // null means the download is finished and the update is being installed.
  if (progress === null) {
    pendingProgress = null;
    update({ progress: null });
    return;
  }
  pendingProgress = progress;
  const delay = snapshot.progress ? PROGRESS_INTERVAL_MS : 0;
  progressTimer = window.setTimeout(() => {
    progressTimer = null;
    if (pendingProgress) update({ progress: pendingProgress });
  }, delay);
}

export const updateStore = {
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => listeners.delete(listener);
  },
  getSnapshot: () => snapshot,

  async check(): Promise<string | null> {
    if (!hasNativeAppLifecycle()) return null;
    if (pendingCheck) return pendingCheck;
    update({ checking: true });
    pendingCheck = (async () => {
      const next = await checkForUpdate();
      await replaceAvailableUpdate(next);
      return next?.version ?? null;
    })();
    try {
      return await pendingCheck;
    } finally {
      pendingCheck = null;
      update({ checking: false });
    }
  },

  openDialog() {
    if (availableUpdate && !snapshot.installing) update({ dialogOpen: true, error: null });
  },

  closeDialog() {
    if (!snapshot.installing) update({ dialogOpen: false });
  },

  /** Downloads and installs the update. The app restarts once that is done;
   * a failure is reported in `error` so the dialog can show it. */
  async install(): Promise<void> {
    const current = availableUpdate;
    if (!current || snapshot.installing) return;
    update({ installing: true, dialogOpen: true, progress: null, error: null });
    try {
      await current.install(reportProgress);
    } catch (cause) {
      update({
        installing: false,
        progress: null,
        error: cause instanceof Error ? cause.message : String(cause),
      });
    }
  },
};

export function useUpdateStore(): UpdateSnapshot {
  return useSyncExternalStore(updateStore.subscribe, updateStore.getSnapshot);
}
