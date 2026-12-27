// 介绍页的少量交互：内容滚进视口时浮现、导航滚过后加底边、在下载区标出当前系统。
// 没有 JS 时页面内容全部可见，只是没有这些增强。

// 滚动显现。开启"减少动态效果"时直接显示。
const reveals = document.querySelectorAll(".reveal");
const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

if (reduceMotion.matches || !("IntersectionObserver" in window)) {
  reveals.forEach((element) => element.classList.add("is-in"));
} else {
  const observer = new IntersectionObserver(
    (entries) => {
      for (const entry of entries) {
        if (!entry.isIntersecting) continue;
        entry.target.classList.add("is-in");
        observer.unobserve(entry.target);
      }
    },
    { rootMargin: "0px 0px -8% 0px" },
  );
  reveals.forEach((element) => observer.observe(element));
}

// 页面滚过顶部后，给吸顶导航加一条底边。
const header = document.querySelector(".site-header");
if (header && "IntersectionObserver" in window) {
  const sentinel = document.createElement("div");
  sentinel.setAttribute("aria-hidden", "true");
  sentinel.style.cssText = "position:absolute;top:0;height:1px;width:1px;";
  document.body.prepend(sentinel);
  new IntersectionObserver(([entry]) => header.classList.toggle("is-scrolled", !entry.isIntersecting)).observe(
    sentinel,
  );
}

// 在下载区标出访客当前的系统；认不出来就都不标。
function detectDesktopOs() {
  if (navigator.userAgentData?.mobile) return "";
  const platform = (navigator.userAgentData?.platform?.trim() || navigator.platform?.trim() || "").toLowerCase();
  if (platform === "macintel") return (navigator.maxTouchPoints ?? 0) > 0 ? "" : "macos";
  if (/^(macos|macintosh|macppc|mac68k|macarm64)$/.test(platform)) return "macos";
  return /^(windows|win32|win64)$/.test(platform) ? "windows" : "";
}
const currentOs = detectDesktopOs();
if (currentOs) document.querySelector(".platforms")?.setAttribute("data-os", currentOs);

// 当前版本和安装包地址跟 OSS 上的统一更新清单 latest.json 走（包含 macOS 与 Windows）。
// 清单里的 url 是应用内更新包，安装包按版本号拼出来。
// 请求失败时保留 HTML 里的链接，没有 JavaScript 时也是这些链接。
const RELEASE_CHANNEL = "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com";
const RELEASE_VERSION = /^\d+\.\d+\.\d+$/;
const RELEASE_INSTALLERS = {
  macos: (version) => `${RELEASE_CHANNEL}/${version}/cursor-byok-${version}-macos-arm64.dmg`,
  "macos-x64": (version) => `${RELEASE_CHANNEL}/${version}/cursor-byok-${version}-macos-x64.dmg`,
  windows: (version) => `${RELEASE_CHANNEL}/${version}/cursor-byok-${version}-windows-x64-setup.exe`,
};

async function showCurrentRelease() {
  const versionLead = document.querySelector("[data-release-version]");
  let manifest;
  try {
    const response = await fetch(`${RELEASE_CHANNEL}/latest.json`, { cache: "no-store" });
    if (!response.ok) return;
    manifest = await response.json();
    if (!RELEASE_VERSION.test(manifest.version)) return;
  } catch {
    // 保留页面上一次部署时写死的链接。
    return;
  }
  const version = manifest.version;
  const platforms = manifest.platforms ?? {};
  if (platforms["macos-aarch64"]) {
    document.querySelector('[data-release="macos"]')?.setAttribute("href", RELEASE_INSTALLERS.macos(version));
  }
  if (platforms["macos-x86_64"]) {
    document.querySelector('[data-release="macos-x64"]')?.setAttribute("href", RELEASE_INSTALLERS["macos-x64"](version));
  }
  if (platforms["windows-x86_64"]) {
    document.querySelector('[data-release="windows"]')?.setAttribute("href", RELEASE_INSTALLERS.windows(version));
  }
  if (versionLead) versionLead.textContent = `当前版本 ${version}。`;
}

void showCurrentRelease();
