import { getCurrentWindow } from "@tauri-apps/api/window";
import { useEffect, useState } from "react";
import { Outlet } from "react-router-dom";
import { desktopPlatform } from "../shared/native/platform";
import styles from "./AppFrame.module.scss";
import { AppHeader } from "./AppHeader";

const currentPlatform = desktopPlatform();
const isNativeDesktop = "__TAURI_INTERNALS__" in window;
document.documentElement.dataset.platform = currentPlatform;
if (isNativeDesktop) {
  document.documentElement.dataset.nativeDesktop = "true";
}

export function AppFrame() {
  const platform = currentPlatform;
  const nativeDesktop = isNativeDesktop;
  const isWindowsNative = nativeDesktop && platform === "windows";
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (!isWindowsNative) return;
    const appWindow = getCurrentWindow();
    let disposed = false;
    let unlisten: (() => void) | undefined;

    const updateMaximized = async () => {
      const next = await appWindow.isMaximized();
      if (!disposed) setMaximized(next);
    };

    void updateMaximized();
    void appWindow.onResized(() => void updateMaximized()).then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    });

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [isWindowsNative]);

  const platformClasses = platform === "windows" ? [styles.windows] : [];

  return (
    <div
      className={[styles.shell, ...platformClasses].filter(Boolean).join(" ")}
      data-native-desktop={nativeDesktop ? "true" : undefined}
      data-maximized={maximized ? "true" : undefined}
    >
      <AppHeader platform={platform} nativeDesktop={nativeDesktop} />
      <Outlet />
    </div>
  );
}
