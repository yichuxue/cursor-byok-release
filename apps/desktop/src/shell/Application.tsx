import type { Gateway } from "cursor-byok/native";
import { appInfo, cleanup, effect, mount, platform, signal } from "nsh";
import { Application, Tray, Window } from "nsh/desktop";
import { t } from "nsh/i18n";
import appIcon from "../../icons/32x32.png";
import trayIcon from "../../icons/tray-macos.png";
import manifest from "../../nsh.json";
import { finishPreferenceWrites, restorePreferences } from "../screens/Settings";
import { isInstalledBuild } from "./Build";
import { createDesktopState, Desktop } from "./Desktop";

export type DesktopGateway = Pick<Gateway,
  "start" | "snapshot" | "onChange" | "shutdown" | "initializeCa" | "setCursorEnabled" |
  "configureExternalApi" |
  "commitSettings" | "setCommitSettings" |
  "callPage" | "callAttempts" | "exportCalls" | "cancelExport" | "overview" | "cancelOverview" |
  "saveDiagnostics" | "cancelDiagnostics" | "storagePreview" | "cancelStoragePreview" | "clearStatistics" | "upgradeBackups" |
  "detailedLogging" | "disableDetailedLogging" | "globalPricing" | "setGlobalPricing" |
  "discoverChannel" | "saveChannel" | "modelPricing" | "setModelPricing" | "setModelsEnabled" |
  "modelLimits" | "setModelLimits" | "setDefault" | "clearDefault" | "reorderModels" | "testModel" | "cancelTest">;

function App(gateway: DesktopGateway, background: boolean) {
  const shown = signal(!background);
  let awaitingFirstOpen = background;
  const quitting = signal(false);
  const state = createDesktopState(gateway, () => shown() && !quitting());
  const title = () => isInstalledBuild(appInfo()) ? "Cursor BYOK" : `Cursor BYOK · ${t("nav.development")}`;

  function reopen() {
    if (quitting()) return;
    awaitingFirstOpen = false;
    if (shown()) {
      const window = Window.get("main");
      window?.show();
      window?.focus();
    } else shown.set(true);
  }

  async function quit() {
    if (quitting()) return;
    quitting.set(true);
    try {
      await Promise.all([gateway.shutdown(), finishPreferenceWrites()]);
      Application.quit();
    } catch {
      quitting.set(false);
      Application.cancelQuitRequest();
      reopen();
    }
  }

  Application.setQuitMode("explicit");
  cleanup(Application.on("reopen", reopen));
  cleanup(Application.on("secondInstance", reopen));
  cleanup(Application.on("quitRequest", quit));
  Application.setQuitRequestOptions({ system: true });
  effect(() => {
    if (awaitingFirstOpen && state.loadFailed()) reopen();
  });
  effect(() => {
    Tray.set({
      icon: platform.os === "macos" ? trayIcon : appIcon,
      tooltip: title(),
      onClick: reopen,
      menu: [
        { label: t("nav.open"), onSelect: reopen },
        { label: t("nav.quit"), onSelect: quit },
      ],
    });
  });
  cleanup(() => Tray.set(null));

  return (
    <Window id="main" title={title()} titleBar={{ style: "hidden", height: 44 }}
      defaultSize={manifest.window.defaultSize} minSize={manifest.window.minSize} restoreBounds
      open={shown()} onOpenChange={({ open }) => shown.set(open)}>
      {() => <Desktop state={state} />}
    </Window>
  );
}

export async function startDesktop(gateway: DesktopGateway) {
  let wakeRequested = false;
  let quitting = false;
  const requestWake = () => { wakeRequested = true; };
  const stopReopen = Application.on("reopen", requestWake);
  const stopSecondInstance = Application.on("secondInstance", requestWake);
  const stopQuit = Application.on("quitRequest", () => {
    quitting = true;
    Application.quit();
  });
  try {
    const background = await restorePreferences();
    if (!quitting) mount(() => App(gateway, background && !wakeRequested));
  } finally {
    stopReopen();
    stopSecondInstance();
    stopQuit();
  }
}
