import { lazy, Suspense, useEffect, useRef } from "react";
import { HashRouter, Navigate, Route, Routes } from "react-router-dom";
import { TooltipProvider } from "./shared/ui/Tooltip";
import { MessageProvider } from "./shared/ui/MessageProvider";
import { useMessage } from "./shared/ui/message";
import { AppFrame } from "./shell/AppFrame";
import { AppLayout } from "./shell/AppLayout";
import { HomePage } from "./features/home/HomePage";
import { useAppStore } from "./shared/store/appStore";
import { updateStore } from "./shared/store/updateStore";

const CallsPage = lazy(() => import("./features/calls/CallsPage").then((m) => ({ default: m.CallsPage })));
const CallDetailsPage = lazy(() => import("./features/calls/CallDetailsPage").then((m) => ({ default: m.CallDetailsPage })));
const CursorSettingsPage = lazy(() => import("./features/models/CursorSettingsPage").then((m) => ({ default: m.CursorSettingsPage })));
const PluginManagementPage = lazy(() => import("./features/plugins/PluginManagementPage").then((m) => ({ default: m.PluginManagementPage })));
const SettingsPage = lazy(() => import("./features/settings/SettingsPage").then((m) => ({ default: m.SettingsPage })));

// The app stays running for days in the background, so a release must reach it
// without a restart. Each check is one request for the update manifest.
const AUTO_UPDATE_CHECK_INTERVAL_MS = 10 * 60 * 1_000;
const INITIAL_UPDATE_CHECK_DELAY_MS = 3_000;

export function App() {
  return (
    <TooltipProvider>
      <HashRouter>
        <Suspense fallback={null}>
          <Routes>
            <Route path="calls/:callId" element={<CallDetailsPage />} />
            <Route element={<AppFrame />}>
              <Route element={<AppLayout />}>
                <Route index element={<HomePage />} />
                <Route path="calls" element={<CallsPage />} />
                <Route path="harness/cursor" element={<CursorSettingsPage />} />
                <Route path="plugins" element={<PluginManagementPage />} />
                <Route path="settings" element={<SettingsPage />} />
              </Route>
              <Route path="*" element={<Navigate to="/" replace />} />
            </Route>
          </Routes>
        </Suspense>
      </HashRouter>
      <AppMessages />
    </TooltipProvider>
  );
}

function AppMessages() {
  const { error } = useAppStore();
  const previousError = useRef<string | null>(null);
  const lastAutomaticUpdateCheckAt = useRef(0);
  const showMessage = useMessage();

  useEffect(() => {
    if (error && error !== previousError.current) showMessage(error);
    previousError.current = error;
  }, [error, showMessage]);

  // Checks on their own; finding an update only makes the header's button appear.
  useEffect(() => {
    let disposed = false;
    const checkAutomatically = () => {
      const now = Date.now();
      if (now - lastAutomaticUpdateCheckAt.current < AUTO_UPDATE_CHECK_INTERVAL_MS) return;
      lastAutomaticUpdateCheckAt.current = now;
      void updateStore.check().catch(() => {
        if (!disposed) lastAutomaticUpdateCheckAt.current = 0;
        // Automatic checks are best-effort; manual checks in Settings report errors.
      });
    };
    const checkWhenVisible = () => {
      if (document.visibilityState === "visible") checkAutomatically();
    };

    const initialTimer = window.setTimeout(checkAutomatically, INITIAL_UPDATE_CHECK_DELAY_MS);
    window.addEventListener("focus", checkAutomatically);
    window.addEventListener("online", checkAutomatically);
    document.addEventListener("visibilitychange", checkWhenVisible);
    const timer = window.setInterval(checkAutomatically, AUTO_UPDATE_CHECK_INTERVAL_MS);
    return () => {
      disposed = true;
      window.clearTimeout(initialTimer);
      window.removeEventListener("focus", checkAutomatically);
      window.removeEventListener("online", checkAutomatically);
      document.removeEventListener("visibilitychange", checkWhenVisible);
      window.clearInterval(timer);
    };
  }, []);

  return <MessageProvider />;
}
