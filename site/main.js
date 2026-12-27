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
const platform = (navigator.userAgentData?.platform ?? navigator.platform ?? "").toLowerCase();
const currentOs = /mac|iphone|ipad/.test(platform) ? "macos" : /win/.test(platform) ? "windows" : "";
if (currentOs) document.querySelector(".platforms")?.setAttribute("data-os", currentOs);

// 当前版本和安装包地址跟 OSS 上的统一更新清单 latest.json 走（包含 macOS 与 Windows）。
// 清单里的 url 是应用内更新包，安装包按版本号拼出来。
// 请求失败或清单损坏时保留 HTML 里的链接，没有 JavaScript 时也是这些链接。
const RELEASE_CHANNEL = "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com";
const RELEASE_APP_ID = "dev.cursorbyok.desktop";
const RELEASE_VERSION = /^\d+\.\d+\.\d+$/;
const RELEASE_SHA256 = /^[0-9a-f]{64}$/i;
const RELEASE_PLATFORMS = [
  {
    platform: "macos-aarch64",
    selector: '[data-release="macos"]',
    artifactSuffix: "-macos-aarch64.app.tar.gz",
    installerSuffix: "-macos-arm64.dmg",
  },
  {
    platform: "macos-x86_64",
    selector: '[data-release="macos-x64"]',
    artifactSuffix: "-macos-x86_64.app.tar.gz",
    installerSuffix: "-macos-x64.dmg",
  },
  {
    platform: "windows-x86_64",
    selector: '[data-release="windows"]',
    artifactSuffix: "-windows-amd64.zip",
    installerSuffix: "-windows-x64-setup.exe",
  },
];

function isPlainObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function isValidPlatformEntry(entry, version, artifactSuffix) {
  if (!isPlainObject(entry)) return false;
  const expectedUrl = `${RELEASE_CHANNEL}/${version}/cursor-byok-${version}${artifactSuffix}`;
  return (
    entry.url === expectedUrl &&
    typeof entry.sha256 === "string" &&
    RELEASE_SHA256.test(entry.sha256) &&
    Number.isSafeInteger(entry.size) &&
    entry.size > 0
  );
}

function parseReleaseManifest(manifest) {
  if (!isPlainObject(manifest)) return null;
  if (manifest.id !== RELEASE_APP_ID) return null;
  if (typeof manifest.version !== "string" || !RELEASE_VERSION.test(manifest.version)) return null;
  if (!isPlainObject(manifest.platforms)) return null;

  const updates = [];
  for (const target of RELEASE_PLATFORMS) {
    if (!Object.prototype.hasOwnProperty.call(manifest.platforms, target.platform)) continue;
    const entry = manifest.platforms[target.platform];
    if (!isValidPlatformEntry(entry, manifest.version, target.artifactSuffix)) return null;
    updates.push({
      selector: target.selector,
      href: `${RELEASE_CHANNEL}/${manifest.version}/cursor-byok-${manifest.version}${target.installerSuffix}`,
    });
  }
  if (updates.length === 0) return null;
  return { version: manifest.version, updates };
}

async function showCurrentRelease() {
  let release;
  try {
    const response = await fetch(`${RELEASE_CHANNEL}/latest.json`, { cache: "no-store" });
    if (!response.ok) return;
    release = parseReleaseManifest(await response.json());
  } catch {
    // 保留页面上一次部署时写死的链接。
    return;
  }
  if (!release) return;
  for (const { selector, href } of release.updates) {
    document.querySelector(selector)?.setAttribute("href", href);
  }
  const versionLead = document.querySelector("[data-release-version]");
  if (versionLead) versionLead.textContent = `当前版本 ${release.version}。`;
}

void showCurrentRelease();
