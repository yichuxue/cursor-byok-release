import { useEffect, useState } from "react";
import { currentAppVersion } from "../shared/native/appLifecycle";
import { formatBytes } from "../shared/format";
import { updateStore, useUpdateStore } from "../shared/store/updateStore";
import { Modal } from "../shared/ui/Modal";
import { ProgressBar } from "../shared/ui/ProgressBar";
import styles from "./UpdateDialog.module.scss";

/** Asks whether to install the update that was found, then shows how far the
 * download has got until the app restarts into the new version. What the version
 * changes is in the notes the header's button shows on hover, not repeated here. */
export function UpdateDialog() {
  const { dialogOpen, availableVersion, installing, progress, error } = useUpdateStore();
  const [version, setVersion] = useState("");

  useEffect(() => {
    if (!dialogOpen) return;
    let disposed = false;
    void currentAppVersion().then((next) => {
      if (!disposed) setVersion(next);
    });
    return () => {
      disposed = true;
    };
  }, [dialogOpen]);

  if (!dialogOpen || !availableVersion) return null;

  // While installing, progress is null once the download is finished.
  const downloading = installing && progress !== null;
  const percent = progress?.total
    ? Math.min(100, Math.round((progress.downloaded / progress.total) * 100))
    : null;
  return <Modal
    id="update-dialog"
    open
    title={t("发现新版本 {version}", { version: availableVersion })}
    busy={installing}
    compact
    closeLabel={t("稍后再说")}
    submitLabel={t("立即更新")}
    onClose={() => updateStore.closeDialog()}
    onSubmit={installing ? undefined : () => void updateStore.install()}
    banner={error ? <span className={styles.error}>{t("安装更新失败：{error}", { error })}</span> : undefined}
  >
    {installing
      ? <div className={styles.progress} aria-live="polite">
          <strong>{downloading ? t("正在下载更新") : t("正在安装更新")}</strong>
          {downloading && <ProgressBar percent={percent} label={t("下载进度")} />}
          <span>
            {downloading
              ? progress?.total
                ? t("已下载 {downloaded} / {total}", { downloaded: formatBytes(progress.downloaded), total: formatBytes(progress.total) })
                : t("已下载 {downloaded}", { downloaded: formatBytes(progress?.downloaded ?? 0) })
              : t("安装完成后会自动重新启动应用。")}
          </span>
        </div>
      : <p className={styles.versions}>
          <span>{version ? t("当前版本 {version}", { version }) : null}</span>
          <span aria-hidden="true">→</span>
          <strong>{availableVersion}</strong>
        </p>}
  </Modal>;
}
