import { getVersion } from "@tauri-apps/api/app";
import { Channel, invoke, isTauri } from "@tauri-apps/api/core";
import { disable, enable, isEnabled } from "@tauri-apps/plugin-autostart";
import { relaunch } from "@tauri-apps/plugin-process";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { api, type DesktopSettings } from "../api";
import { desktopPlatform } from "./platform";

export function hasNativeAppLifecycle(): boolean {
  return isTauri();
}

export function hasDockVisibilitySetting(): boolean {
  return hasNativeAppLifecycle() && desktopPlatform() === "macos";
}

export async function currentAppVersion(): Promise<string> {
  return hasNativeAppLifecycle() ? getVersion() : "dev";
}

export async function readAutostart(): Promise<boolean> {
  return isEnabled();
}

export async function writeAutostart(enabled: boolean): Promise<void> {
  await (enabled ? enable() : disable());
}

export async function readDesktopSettings(): Promise<DesktopSettings> {
  return api.desktopSettings();
}

export async function writeSilentStart(silentStart: boolean): Promise<void> {
  const settings = await readDesktopSettings();
  await api.setDesktopSettings({ ...settings, silent_start: silentStart });
}

export async function writeDockIconVisibility(visible: boolean): Promise<void> {
  const settings = await readDesktopSettings();
  await invoke("set_dock_icon_visible", { visible });
  try {
    await api.setDesktopSettings({ ...settings, show_dock_icon: visible });
  } catch (cause) {
    await invoke("set_dock_icon_visible", { visible: settings.show_dock_icon }).catch(() => {});
    throw cause;
  }
}

/** How far an update download has got; null once the download is finished. */
export type UpdateProgress = { downloaded: number; total: number | null } | null;

export type AppUpdate = {
  version: string;
  /** The release notes of the new version, in Markdown. */
  notes: string;
  /** Downloads and installs the update, then restarts the app. */
  install(onProgress: (progress: UpdateProgress) => void): Promise<void>;
  close(): Promise<void>;
};

type PortableUpdateInfo = {
  version: string;
  body: string | null;
};

export async function checkForUpdate(): Promise<AppUpdate | null> {
  if (desktopPlatform() === "windows") {
    const update = await invoke<PortableUpdateInfo | null>("check_portable_update");
    if (!update) return null;
    return {
      version: update.version,
      notes: update.body ?? "",
      install: (onProgress) => {
        const downloaded = new Channel<UpdateProgress>();
        downloaded.onmessage = onProgress;
        return invoke("install_portable_update", { expectedVersion: update.version, onProgress: downloaded });
      },
      close: async () => {},
    };
  }

  const update: Update | null = await check();
  if (!update) return null;
  return {
    version: update.version,
    notes: update.body ?? "",
    install: async (onProgress) => {
      // The updater reports each chunk; the running total is ours to keep.
      let downloaded = 0;
      let total: number | null = null;
      await update.downloadAndInstall((event) => {
        if (event.event === "Started") {
          downloaded = 0;
          total = event.data.contentLength ?? null;
        } else if (event.event === "Progress") {
          downloaded += event.data.chunkLength;
        } else {
          onProgress(null);
          return;
        }
        onProgress({ downloaded, total });
      });
      await invoke("prepare_for_update_relaunch", { preserve: true }).catch(() => {});
      try {
        await relaunch();
      } catch (error) {
        await invoke("prepare_for_update_relaunch", { preserve: false }).catch(() => {});
        throw error;
      }
    },
    close: () => update.close(),
  };
}
