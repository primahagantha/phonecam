document.addEventListener("DOMContentLoaded", () => {
  // Mobile navigation drawer
  const menuToggle = document.getElementById("mobile-menu-toggle");
  const mobileDrawer = document.getElementById("mobile-nav-drawer");

  if (menuToggle && mobileDrawer) {
    menuToggle.addEventListener("click", () => {
      const expanded = menuToggle.getAttribute("aria-expanded") === "true";
      menuToggle.setAttribute("aria-expanded", String(!expanded));
      mobileDrawer.hidden = expanded;
    });

    mobileDrawer.querySelectorAll("a").forEach((link) => {
      link.addEventListener("click", () => {
        menuToggle.setAttribute("aria-expanded", "false");
        mobileDrawer.hidden = true;
      });
    });
  }

  // Studio Lab tabs
  const tabs = document.querySelectorAll(".lab-tab");
  const panels = document.querySelectorAll(".lab-panel");

  if (tabs.length && panels.length) {
    tabs.forEach((tab) => {
      tab.addEventListener("click", () => {
        tabs.forEach((t) => t.setAttribute("aria-selected", "false"));
        panels.forEach((p) => (p.hidden = true));

        tab.setAttribute("aria-selected", "true");
        const targetId = tab.getAttribute("aria-controls");
        const targetPanel = document.getElementById(targetId);
        if (targetPanel) {
          targetPanel.hidden = false;
        }
      });
    });
  }

  // Fetch latest GitHub release version & direct Windows installer URL (graceful fallback to v1.6.4)
  fetch("https://api.github.com/repos/primahagantha/phonecam/releases/latest")
    .then((res) => (res.ok ? res.json() : null))
    .then((data) => {
      if (!data) return;
      if (data.tag_name) {
        const navBadge = document.getElementById("nav-version-text");
        const dlVersion = document.getElementById("download-version-text");
        if (navBadge) navBadge.textContent = data.tag_name;
        if (dlVersion) dlVersion.textContent = data.tag_name;
      }
      if (Array.isArray(data.assets)) {
        const setHref = (id, predicate) => {
          const el = document.getElementById(id);
          const asset = data.assets.find(predicate);
          if (el && asset && asset.browser_download_url) {
            el.href = asset.browser_download_url;
          }
        };
        setHref("hero-download-btn", (a) => a.name && a.name.endsWith(".exe"));
        setHref("dl-win-exe", (a) => a.name && a.name.endsWith(".exe"));
        setHref("dl-win-zip", (a) => a.name && a.name.endsWith("windows-x64.zip"));
        setHref("dl-android-apk", (a) => a.name === "PhoneCam.apk" || a.name === "PhoneCam-universal.apk");
        setHref("dl-android-arm64", (a) => a.name === "PhoneCam-arm64-v8a.apk");
        setHref("dl-android-armv7", (a) => a.name === "PhoneCam-armeabi-v7a.apk");
        setHref("dl-android-x86_64", (a) => a.name === "PhoneCam-x86_64.apk");
        setHref("dl-linux-tar", (a) => a.name && a.name.endsWith(".tar.gz"));
        setHref("dl-sha256", (a) => a.name === "SHA256SUMS.txt");
      }
    })
    .catch(() => {
      // Offline or rate-limited; keep static v1.6.4 fallback
    });
});
