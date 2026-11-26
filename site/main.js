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

// 当前版本和安装包地址跟 OSS 上的更新清单走。latest.json 是 macOS，
// portable-latest.json 是 Windows；清单里的 url 是应用内更新包，安装包按版本号拼出来。
// 请求失败时保留 HTML 里的链接，没有 JavaScript 时也是这些链接。
const RELEASE_CHANNEL = "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com";
const RELEASE_VERSION = /^\d+\.\d+\.\d+$/;
const RELEASE_INSTALLERS = {
  macos: (version) => `${RELEASE_CHANNEL}/${version}/cursor-byok-${version}-macos-arm64.dmg`,
  windows: (version) => `${RELEASE_CHANNEL}/${version}/cursor-byok-${version}-windows-x64-setup.exe`,
};

async function releaseVersion(name) {
  const response = await fetch(`${RELEASE_CHANNEL}/${name}`, { cache: "no-store" });
  if (!response.ok) throw new Error(String(response.status));
  const manifest = await response.json();
  if (!RELEASE_VERSION.test(manifest.version)) throw new Error("version");
  return manifest.version;
}

async function showCurrentRelease() {
  const versionLead = document.querySelector("[data-release-version]");
  const manifests = [
    ["macos", "latest.json"],
    ["windows", "portable-latest.json"],
  ];
  const versions = {};
  await Promise.all(
    manifests.map(async ([platform, name]) => {
      try {
        versions[platform] = await releaseVersion(name);
      } catch {
        // 保留页面上一次部署时写死的链接。
      }
    }),
  );
  for (const [platform, version] of Object.entries(versions)) {
    document.querySelector(`[data-release="${platform}"]`)?.setAttribute("href", RELEASE_INSTALLERS[platform](version));
  }
  const shown = [...new Set(Object.values(versions))];
  if (!versionLead || shown.length === 0) return;
  versionLead.textContent =
    shown.length === 1
      ? `当前版本 ${shown[0]}。`
      : `当前版本 macOS ${versions.macos}，Windows ${versions.windows}。`;
}

void showCurrentRelease();
