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

  // Auto-detect visitor OS for primary Hero Download button
  const heroBtn = document.getElementById("hero-download-btn");
  const heroIcon = document.getElementById("hero-os-icon");
  const heroLabel = document.getElementById("hero-download-label");

  const OS_ICONS = {
    windows: '<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor"><path d="M3 5.45L10.94 4.35V11.5H3V5.45ZM11.88 4.22L21 2.95V11.5H11.88V4.22ZM3 12.45H10.94V19.65L3 18.55V12.45ZM11.88 12.45H21V21.05L11.88 19.78V12.45Z"/></svg>',
    android: '<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor"><path d="M17.6 9.48l1.84-3.18c.16-.31.04-.69-.26-.85-.29-.15-.65-.06-.83.22l-1.88 3.24a11.43 11.43 0 00-8.94 0L5.65 5.67c-.19-.28-.54-.37-.83-.22-.3.16-.42.54-.26.85l1.84 3.18C3.65 11.03 1.78 13.79 1.5 17h21c-.28-3.21-2.15-5.97-4.9-7.52zM7 14c-.55 0-1-.45-1-1s.45-1 1-1 1 .45 1 1-.45 1-1 1zm10 0c-.55 0-1-.45-1-1s.45-1 1-1 1 .45 1 1-.45 1-1 1z"/></svg>',
    linux: '<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="4 17 10 11 4 5"></polyline><line x1="12" y1="19" x2="20" y2="19"></line></svg>'
  };

  function detectOS() {
    const ua = (navigator.userAgent || "").toLowerCase();
    const plat = ((navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || "").toLowerCase();
    if (/android/.test(ua)) return "android";
    if (/win/.test(plat) || /windows/.test(ua)) return "windows";
    if (/linux/.test(plat) || /linux/.test(ua)) return "linux";
    return "windows";
  }

  const detectedOS = detectOS();
  if (heroBtn && heroIcon && heroLabel) {
    if (detectedOS === "android") {
      heroIcon.innerHTML = OS_ICONS.android;
      heroLabel.textContent = "Download APK (Android)";
      heroBtn.href = "https://github.com/primahagantha/phonecam/releases/download/v1.6.4/PhoneCam.apk";
    } else if (detectedOS === "linux") {
      heroIcon.innerHTML = OS_ICONS.linux;
      heroLabel.textContent = "Download for Linux";
      heroBtn.href = "https://github.com/primahagantha/phonecam/releases/download/v1.6.4/PhoneCam-v1.6.4-linux-x64.tar.gz";
    } else {
      heroIcon.innerHTML = OS_ICONS.windows;
      heroLabel.textContent = "Download for Windows";
      heroBtn.href = "https://github.com/primahagantha/phonecam/releases/download/v1.6.4/PhoneCam-Setup-1.6.4.exe";
    }
  }

  // Hero download split-button dropdown
  const dlSplit = document.getElementById("hero-download-split");
  const dlToggle = document.getElementById("hero-download-toggle");
  const dlMenu = document.getElementById("hero-download-menu");

  if (dlSplit && dlToggle && dlMenu) {
    const closeMenu = () => {
      dlToggle.setAttribute("aria-expanded", "false");
      dlMenu.hidden = true;
    };

    dlToggle.addEventListener("click", (e) => {
      e.stopPropagation();
      const expanded = dlToggle.getAttribute("aria-expanded") === "true";
      dlToggle.setAttribute("aria-expanded", String(!expanded));
      dlMenu.hidden = expanded;
    });

    dlMenu.querySelectorAll("a").forEach((link) => {
      link.addEventListener("click", () => closeMenu());
    });

    document.addEventListener("click", (e) => {
      if (!dlSplit.contains(e.target)) closeMenu();
    });

    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && !dlMenu.hidden) {
        closeMenu();
        dlToggle.focus();
      }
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
        if (detectedOS === "android") {
          setHref("hero-download-btn", (a) => a.name === "PhoneCam.apk" || a.name === "PhoneCam-universal.apk");
        } else if (detectedOS === "linux") {
          setHref("hero-download-btn", (a) => a.name && a.name.endsWith(".tar.gz"));
        } else {
          setHref("hero-download-btn", (a) => a.name && a.name.endsWith(".exe"));
        }
        setHref("dl-win-exe", (a) => a.name && a.name.endsWith(".exe"));
        setHref("dl-win-zip", (a) => a.name && a.name.endsWith("windows-x64.zip"));
        setHref("dl-android-apk", (a) => a.name === "PhoneCam.apk" || a.name === "PhoneCam-universal.apk");
        setHref("dl-android-arm64", (a) => a.name === "PhoneCam-arm64-v8a.apk");
        setHref("dl-android-armv7", (a) => a.name === "PhoneCam-armeabi-v7a.apk");
        setHref("dl-android-x86_64", (a) => a.name === "PhoneCam-x86_64.apk");
        setHref("dl-linux-tar", (a) => a.name && a.name.endsWith(".tar.gz"));
        setHref("dl-sha256", (a) => a.name === "SHA256SUMS.txt");

        setHref("menu-win-exe", (a) => a.name && a.name.endsWith(".exe"));
        setHref("menu-win-zip", (a) => a.name && a.name.endsWith("windows-x64.zip"));
        setHref("menu-android-universal", (a) => a.name === "PhoneCam.apk" || a.name === "PhoneCam-universal.apk");
        setHref("menu-android-arm64", (a) => a.name === "PhoneCam-arm64-v8a.apk");
        setHref("menu-android-armv7", (a) => a.name === "PhoneCam-armeabi-v7a.apk");
        setHref("menu-android-x86_64", (a) => a.name === "PhoneCam-x86_64.apk");
        setHref("menu-linux-tar", (a) => a.name && a.name.endsWith(".tar.gz"));
        setHref("menu-sha256", (a) => a.name === "SHA256SUMS.txt");

        setHref("quick-win-exe", (a) => a.name && a.name.endsWith(".exe"));
        setHref("quick-win-zip", (a) => a.name && a.name.endsWith("windows-x64.zip"));
        setHref("quick-android-apk", (a) => a.name === "PhoneCam.apk" || a.name === "PhoneCam-universal.apk");
        setHref("quick-android-arm64", (a) => a.name === "PhoneCam-arm64-v8a.apk");
        setHref("quick-android-armv7", (a) => a.name === "PhoneCam-armeabi-v7a.apk");
        setHref("quick-android-x86_64", (a) => a.name === "PhoneCam-x86_64.apk");
        setHref("quick-linux-tar", (a) => a.name && a.name.endsWith(".tar.gz"));
      }
    })
    .catch(() => {
      // Offline or rate-limited; keep static v1.6.4 fallback
    });
});
