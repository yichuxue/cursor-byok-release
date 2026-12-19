import type { AppInfo } from "nsh";

export function isInstalledBuild(build: Pick<AppInfo, "id" | "development">) {
  return build.development === false && build.id === "dev.cursorbyok.desktop";
}
