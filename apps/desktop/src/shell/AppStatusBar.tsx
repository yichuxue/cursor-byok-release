import { useCallback, useEffect, useState } from "react";
import { useNavigate } from "react-router-dom";
import { api, configuredPluginModels } from "../shared/api";
import { currentAppVersion } from "../shared/native/appLifecycle";
import { appStore, useAppStore } from "../shared/store/appStore";
import { ConfirmDialog } from "../shared/ui/ConfirmDialog";
import { Icon } from "../shared/ui/Icon";
import { TooltipTrigger } from "../shared/ui/TooltipTrigger";
import { bookOpenIcon, moonIcon, sunIcon } from "../shared/ui/icons";
import { useMessage } from "../shared/ui/message";
import styles from "./AppStatusBar.module.scss";

const tutorialReadStorageKey = "cursor-byok:tutorial-read";
const tutorialUrl = "https://agent.yichuxue.com/cursor-byok/docs/";

export function AppStatusBar() {
  const { cursorHarness, defaultModelId, models, plugins, ports, theme } = useAppStore();
  const navigate = useNavigate();
  const message = useMessage();
  const [version, setVersion] = useState("…");
  const [confirmTutorial, setConfirmTutorial] = useState(false);
  const [tutorialRead, setTutorialRead] = useState(() => {
    try {
      return localStorage.getItem(tutorialReadStorageKey) === "true";
    } catch {
      return false;
    }
  });

  useEffect(() => {
    let disposed = false;
    void currentAppVersion().then((next) => {
      if (!disposed) setVersion(next);
    });
    return () => { disposed = true; };
  }, []);

  const openTutorial = useCallback(() => {
    setConfirmTutorial(false);
    void api.openExternalUrl(tutorialUrl)
      .then(() => {
        setTutorialRead(true);
        try {
          localStorage.setItem(tutorialReadStorageKey, "true");
        } catch {
          // Read state remains valid for the current session when storage is unavailable.
        }
      })
      .catch((cause) => message(cause instanceof Error ? cause.message : String(cause)));
  }, [message]);

  const takenOver = cursorHarness?.settings_applied ?? false;
  const caReady = cursorHarness?.ca === "ready";
  const pluginModels = configuredPluginModels(plugins);
  const defaultModelName = defaultModelId
    ? models.find((m) => m.model_hash === defaultModelId)?.display_name
      ?? pluginModels.find((m) => m.id === defaultModelId)?.displayName
      ?? defaultModelId
    : null;
  const nextTheme = theme === "default-dark" ? "default-light" : "default-dark";

  return <>
    <footer className={styles.root} aria-label={t("运行状态栏")}>
      <div className={styles.group}>
        <button
          type="button"
          className={[styles.takeoverPill, takenOver ? styles.takeoverActive : ""].filter(Boolean).join(" ")}
          onClick={() => navigate("/harness/cursor")}
        >
          <span className={styles.dot} aria-hidden="true" />
          <span>{takenOver ? t("Cursor 已接管") : t("Cursor 未接管")}</span>
        </button>

        <span className={styles.item}>
          <span className={styles.itemLabel}>{t("默认")}</span>
          <strong className={styles.itemValue}>{defaultModelName ?? t("未设置")}</strong>
        </span>

        {ports.proxy_port > 0 && (
          <span className={`${styles.item} ${styles.portsItem}`}>
            <span className={styles.itemLabel}>{t("代理")}</span>
            <code className={styles.mono}>:{ports.proxy_port}</code>
            <span className={styles.sep}>·</span>
            <span className={styles.itemLabel}>{t("服务")}</span>
            <code className={styles.mono}>:{ports.service_port}</code>
          </span>
        )}
      </div>

      <div className={styles.group}>
        <button
          type="button"
          className={[styles.statusLink, caReady ? styles.statusReady : styles.statusWarn].filter(Boolean).join(" ")}
          onClick={() => navigate("/harness/cursor")}
        >
          {caReady ? t("CA 已信任") : t("CA 待配置")}
        </button>

        <span className={styles.divider} aria-hidden="true" />

        <button
          type="button"
          className={styles.barButton}
          aria-label={`${t("使用教程")}${tutorialRead ? "" : `，${t("未读")}`}`}
          onClick={() => setConfirmTutorial(true)}
        >
          <Icon icon={bookOpenIcon} size="1.05em" />
          <span>{t("使用教程")}</span>
          {!tutorialRead && <span className={styles.unreadDot} aria-hidden="true" />}
        </button>

        <span className={styles.divider} aria-hidden="true" />

        <TooltipTrigger label={theme === "default-dark" ? t("切换到亮色主题") : t("切换到暗色主题")}>
          <button
            type="button"
            className={styles.barButton}
            onClick={() => appStore.selectTheme(nextTheme)}
          >
            <Icon icon={theme === "default-dark" ? moonIcon : sunIcon} size="1.05em" />
            <span>{theme === "default-dark" ? t("暗色主题") : t("亮色主题")}</span>
          </button>
        </TooltipTrigger>

        <span className={styles.divider} aria-hidden="true" />

        <span className={styles.version}>v{version}</span>
      </div>
    </footer>
    <ConfirmDialog
      id="open-tutorial-dialog"
      open={confirmTutorial}
      title={t("打开使用教程？")}
      cancelLabel={t("取消")}
      confirmLabel={t("打开教程")}
      onCancel={() => setConfirmTutorial(false)}
      onConfirm={openTutorial}
    >
      <p>{t("将在系统浏览器中打开使用教程，是否继续？")}</p>
    </ConfirmDialog>
  </>;
}
