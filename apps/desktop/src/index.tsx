import { invoke } from "@tauri-apps/api/core";
import { flushSync } from "react-dom";
import ReactDOM from "react-dom/client";
import { I18nRoot } from "./i18n/I18nRoot";
import { initializeI18n } from "./i18n/store";
import { appStore } from "./shared/store/appStore";
import { applyTheme } from "./shared/theme/theme";
import "./styles/globals.scss";

initializeI18n();
applyTheme(appStore.getSnapshot().theme);
void appStore.refresh();

const root = ReactDOM.createRoot(document.getElementById("root")!);
flushSync(() => {
  root.render(<I18nRoot />);
});

if ("__TAURI_INTERNALS__" in window) {
  let revealed = false;
  const reveal = () => {
    if (revealed) {
      return;
    }
    revealed = true;
    void invoke("show_main_window").catch(() => {});
  };
  // Windows 隐藏态 WebView2 可能节流 requestAnimationFrame;
  // flushSync 已完成首屏 DOM 挂载,用 50ms 竞速避免等待 Rust 1.5s 兜底。
  requestAnimationFrame(() => requestAnimationFrame(reveal));
  window.setTimeout(reveal, 50);
}
