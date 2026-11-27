import { Suspense } from "react";
import { useState } from "react";
import KeepAliveRouteOutlet from "keepalive-for-react-router";
import { useLocation } from "react-router-dom";
import { PageLayout } from "./layout/PageLayout";
import controls from "../shared/ui/Controls.module.scss";
import { Icon } from "../shared/ui/Icon";
import { TooltipTrigger } from "../shared/ui/TooltipTrigger";
import { refreshIcon } from "../shared/ui/icons";
import { appStore, useAppStore } from "../shared/store/appStore";
import { AppStatusBar } from "./AppStatusBar";
import styles from "./AppLayout.module.scss";
import { PageActionsTarget } from "./PageActions";
import { PageErrorBoundary } from "./PageErrorBoundary";
import { UpdateDialog } from "./UpdateDialog";

const keptAlivePages = ["/", "/calls", "/settings", "/harness/cursor", "/plugins"];

export function AppLayout() {
  const { busy } = useAppStore();
  const location = useLocation();
  const [leftActionTarget, setLeftActionTarget] = useState<HTMLDivElement | null>(null);
  const [rightActionTarget, setRightActionTarget] = useState<HTMLDivElement | null>(null);

  return (
    <PageLayout className={styles.root} footer={<AppStatusBar />}>
      <main className={styles.content}>
        <div className={styles.actionRegion}>
          <div className={styles.actions}>
            <div ref={setLeftActionTarget} className={styles.pageActions} />
            {location.pathname !== "/" && (
              <TooltipTrigger label={t("刷新")}>
                <button
                  type="button"
                  className={controls.iconButton}
                  aria-label={t("刷新")}
                  disabled={busy}
                  onClick={() => void appStore.refresh({ includeCalls: location.pathname === "/calls" })}
                >
                  <Icon className={busy ? controls.spin : ""} icon={refreshIcon} size="1.1em" />
                </button>
              </TooltipTrigger>
            )}
            <div ref={setRightActionTarget} className={styles.pageActions} />
          </div>
          <UpdateDialog />
        </div>
        <PageActionsTarget.Provider value={{ left: leftActionTarget, right: rightActionTarget }}>
          <PageErrorBoundary className={styles.pageError} resetKey={location.pathname}>
            <Suspense fallback={<div className={styles.pageSkeleton} aria-hidden="true" />}>
              <KeepAliveRouteOutlet
                activeCacheKey={location.pathname}
                include={keptAlivePages}
                max={keptAlivePages.length}
                enableActivity
                containerClassName={styles.keepAliveContainer}
                cacheNodeClassName={styles.keepAlivePage}
              />
            </Suspense>
          </PageErrorBoundary>
        </PageActionsTarget.Provider>
      </main>
    </PageLayout>
  );
}
