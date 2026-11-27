import { flushSync } from "react-dom";
import ReactDOM from "react-dom/client";
import { I18nRoot } from "./i18n/I18nRoot";
import { initializeI18n } from "./i18n/store";
import { appStore } from "./shared/store/appStore";
import { applyTheme } from "./shared/theme/theme";
import "./styles/globals.scss";

initializeI18n();
applyTheme(appStore.getSnapshot().theme);

const root = ReactDOM.createRoot(document.getElementById("root")!);
flushSync(() => {
  root.render(<I18nRoot />);
});

requestAnimationFrame(() => {
  void appStore.refresh();
});
