import { appInfo, cleanup, effect, mount, platform, signal } from "nsh";
import { Application, Tray, Window } from "nsh/desktop";
import { t } from "nsh/i18n";
import appIcon from "../../icons/32x32.png";
import trayIcon from "../../icons/tray-macos.svg";
import manifest from "../../nsh.json";
import { finishPreferenceWrites, restorePreferences } from "../screens/Settings";
import { isInstalledBuild } from "./Build";
import { createDesktopState, Desktop } from "./Desktop";
import type { DesktopGateway } from "./GatewayTypes";
import type { UpdaterDriver } from "./Updater";

export type { DesktopGateway } from "./GatewayTypes";

function App(gateway: DesktopGateway, background: boolean, updaterDriver?: UpdaterDriver) {
  const shown = signal(!background);
  let awaitingFirstOpen = background;
  const quitting = signal(false);
  const state = createDesktopState(gateway, () => shown() && !quitting(), updaterDriver);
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
        { label: t("updater.trayCheck"), onSelect: () => { reopen(); void state.updater.checkNow({ openDialog: true }); } },
        { label: t("nav.quit"), onSelect: quit },
      ],
    });
  });
  cleanup(() => Tray.set(null));

  return (
    <Window
      id="main"
      title={title()}
      titleBar={{
        style: "hidden",
        height: 52,
        ...(platform.os === "macos" ? { controlsOffset: { x: 18, y: 19 } } : {}),
      }}
      defaultSize={manifest.window.defaultSize} minSize={manifest.window.minSize} restoreBounds
      open={shown()} onOpenChange={({ open }) => shown.set(open)}>
      {() => <Desktop state={state} />}
    </Window>
  );
}

export async function startDesktop(gateway: DesktopGateway, updaterDriver?: UpdaterDriver) {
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
    if (!quitting) mount(() => App(gateway, background && !wakeRequested, updaterDriver));
  } finally {
    stopReopen();
    stopSecondInstance();
    if (!quitting) stopQuit();
  }
}
