import { NavLink } from "react-router-dom";
import appIcon from "../../src-tauri/icons/32x32.png";
import { useAppStore } from "../shared/store/appStore";
import { useUpdateStore } from "../shared/store/updateStore";
import type { DesktopPlatform } from "../shared/native/platform";
import { MacTrafficLights } from "./MacTrafficLights";
import { UpdateButton } from "./UpdateButton";
import { WindowControls } from "./WindowControls";
import styles from "./AppHeader.module.scss";

type AppHeaderProps = {
  platform: DesktopPlatform;
  nativeDesktop: boolean;
};

export function AppHeader({ platform, nativeDesktop }: AppHeaderProps) {
  const { cursorHarness } = useAppStore();
  const { availableVersion } = useUpdateStore();
  const showMacTrafficLights = !nativeDesktop && platform === "macos";
  const showNativeUi = nativeDesktop && platform !== "macos";

  const navItems = [
    { path: "/", label: t("数据概览"), end: true },
    { path: "/calls", label: t("调用明细") },
    { path: "/harness/cursor", label: t("Cursor 模型") },
    { path: "/plugins", label: t("插件配置") },
    { path: "/settings", label: t("系统设置") },
  ];

  return (
    <header className={styles.root}>
      <div className={styles.dragLayer} data-tauri-drag-region aria-hidden="true" />
      <div className={styles.uiLayer}>
        <div className={styles.leading}>
          {showMacTrafficLights && <MacTrafficLights />}
          {showNativeUi && <div className={styles.identity} aria-label="Cursor BYOK">
            <img src={appIcon} alt="" />
            <span>Cursor BYOK</span>
          </div>}
        </div>
        <nav className={styles.capsule} aria-label={t("主菜单")}>
          {navItems.map((item) => (
            <NavLink
              key={item.path}
              to={item.path}
              end={item.end}
              className={({ isActive }) => [styles.navItem, isActive ? styles.navItemActive : ""].filter(Boolean).join(" ")}
            >
              <span>{item.label}</span>
              {item.path === "/harness/cursor" && cursorHarness?.settings_applied && (
                <span className={styles.takenDot} aria-hidden="true" />
              )}
              {item.path === "/settings" && availableVersion && (
                <span className={styles.alertDot} aria-hidden="true" />
              )}
            </NavLink>
          ))}
        </nav>
        <div className={styles.trailing}>
          <UpdateButton />
          {showNativeUi && <WindowControls />}
        </div>
      </div>
    </header>
  );
}
