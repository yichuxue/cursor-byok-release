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
