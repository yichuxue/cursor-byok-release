import { host, mount, signal, Storage, View } from "nsh";
import { Application, Window } from "nsh/desktop";
import { createLoginItem, LaunchAtLogin } from "../screens/LaunchAtLogin";
import { createToastController, ToastContext, ToastViewport } from "../ui/Toast";

let enabled = host.params.enabled === true;
let reads = 0;
const writes: boolean[] = [];
const delay = () => new Promise<void>(resolve => setTimeout(resolve, 1000));
host.on("system", (value: boolean) => { enabled = value; });

const item = createLoginItem({
  async launchAtLogin() {
    const current = ++reads;
    const snapshot = enabled;
    await Storage.setItem("reads", String(current));
    if (host.params.slowRead === current) await delay();
    if (host.params.failRead === current) throw new Error("PRIVATE_LOGIN_READ");
    return snapshot;
  },
  async setLaunchAtLogin(value) {
    const current = writes.push(value);
    await Storage.setItem("writes", JSON.stringify(writes));
    if (host.params.slowWrite === current) await delay();
    if (host.params.failWrite === current) throw new Error("PRIVATE_LOGIN_WRITE");
    if (host.params.ignoreWrite !== current) enabled = value;
  },
});

mount(() => {
  const visible = signal(true);
  const showSettings = signal(true);
  const toast = createToastController(visible);
  host.on("showSettings", (value: boolean) => showSettings.set(value));
  Application.setQuitMode("explicit");
  Application.on("reopen", () => visible.set(true));
  return (
    <Window id="main" open={visible()} onOpenChange={({ open }) => visible.set(open)}>
      {() => (
        <ToastContext.Provider value={toast}>
          <View class="min-h-0 flex-1">
            <If when={showSettings()}><LaunchAtLogin item={item} /></If>
            <ToastViewport />
          </View>
        </ToastContext.Provider>
      )}
    </Window>
  );
});
