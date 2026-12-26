document.addEventListener("DOMContentLoaded", () => {
  const contents = document.getElementById("guide-contents");
  if (contents) {
    const narrow = window.matchMedia("(max-width: 960px)");
    const update = () => { contents.open = !narrow.matches; };
    update();
    narrow.addEventListener("change", update);
  }

  // Mobile navigation drawer
  const menuToggle = document.getElementById("mobile-menu-toggle");
  const mobileDrawer = document.getElementById("mobile-nav-drawer");

  if (menuToggle && mobileDrawer) {
    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape" && !mobileDrawer.hidden) {
        mobileDrawer.hidden = true;
        menuToggle.setAttribute("aria-expanded", "false");
        menuToggle.focus();
      }
    });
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

  const scene = document.getElementById("demo-scene");
  if (scene) {
    let locked = false;
    let zoomed = false;
    let overlay = "";
    const pointer = document.getElementById("demo-pointer");
    const halo = document.getElementById("demo-halo");
    const lock = document.getElementById("demo-lock");
    const zoom = document.getElementById("demo-zoom");
    function draw() {
      const pointing = overlay === "pointer";
      lock.disabled = zoom.disabled = pointing;
      pointer.setAttribute("aria-pressed", String(pointing));
      halo.setAttribute("aria-pressed", String(overlay === "halo"));
      for (const id of ["demo-tip", "demo-tip-ring"]) {
        document.getElementById(id).setAttribute("visibility", pointing ? "visible" : "hidden");
      }
      document.getElementById("demo-halo-mark").setAttribute("visibility", overlay === "halo" ? "visible" : "hidden");
      lock.setAttribute("aria-pressed", String(locked));
      zoom.setAttribute("aria-pressed", String(zoomed));
      scene.setAttribute("transform", zoomed ? "translate(-44 -18) scale(2)" : "scale(1)");
      document.getElementById("demo-state").textContent =
        (locked ? "Framing locked" : "Following presenter") + (zoomed ? " · 2×" : " · 1×") +
        (pointing ? " · Pointer on, gesture commands paused" : overlay ? " · Halo" : "");
    }
    pointer.onclick = () => {
      overlay = overlay === "pointer" ? "" : "pointer";
      if (overlay) zoomed = false;
      draw();
    };
    halo.onclick = () => { overlay = overlay === "halo" ? "" : "halo"; draw(); };
    lock.onclick = () => { locked = !locked; draw(); };
    zoom.onclick = () => { zoomed = !zoomed; draw(); };
    document.getElementById("demo-reset").onclick = () => { locked = zoomed = false; overlay = ""; draw(); };
  }

  // Studio Lab tabs
  const tabs = document.querySelectorAll(".lab-tab");
  const panels = document.querySelectorAll(".lab-panel");

  if (tabs.length && panels.length) {
    tabs.forEach((tab, index) => {
      tab.tabIndex = index === 0 ? 0 : -1;
      tab.addEventListener("keydown", (event) => {
        const move = { ArrowRight: index + 1, ArrowLeft: index - 1, Home: 0, End: tabs.length - 1 }[event.key];
        if (move === undefined) return;
        event.preventDefault();
        const next = tabs[(move + tabs.length) % tabs.length];
        next.focus();
        next.click();
      });
      tab.addEventListener("click", () => {
        tabs.forEach((t) => {
          t.setAttribute("aria-selected", "false");
          t.tabIndex = t === tab ? 0 : -1;
        });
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
      heroBtn.href = document.getElementById("dl-android-apk").href;
    } else if (detectedOS === "linux") {
      heroIcon.innerHTML = OS_ICONS.linux;
      heroLabel.textContent = "Download for Linux";
      heroBtn.href = document.getElementById("dl-linux-tar").href;
    } else {
      heroIcon.innerHTML = OS_ICONS.windows;
      heroLabel.textContent = "Download for Windows";
      heroBtn.href = document.getElementById("dl-win-exe").href;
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

    const choices = [...dlMenu.querySelectorAll("a")];
    dlSplit.addEventListener("keydown", (event) => {
      if (event.target !== dlToggle && !dlMenu.contains(event.target)) return;
      const index = choices.indexOf(event.target);
      let next;
      switch (event.key) {
        case "ArrowDown": next = (index + 1) % choices.length; break;
        case "ArrowUp": next = index <= 0 ? choices.length - 1 : index - 1; break;
        case "Home": next = 0; break;
        case "End": next = choices.length - 1; break;
        default: return;
      }
      event.preventDefault();
      dlToggle.setAttribute("aria-expanded", "true");
      dlMenu.hidden = false;
      choices[next].focus();
    });
    dlSplit.addEventListener("focusout", (event) => {
      if (event.relatedTarget && !dlSplit.contains(event.relatedTarget)) closeMenu();
    });
    choices.forEach((link) => {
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
});

const grade = document.querySelector("#grade");
if (grade) {
  const strength = grade.querySelector("#strength");
  const sample = grade.querySelector("img");
  function previewColor() {
    const amount = Number(strength.value) / 100;
    const looks = {
      natural: "none",
      warm: `sepia(${amount * 0.32}) saturate(${1 + amount * 0.25})`,
      cool: `hue-rotate(${amount * 12}deg) saturate(${1 - amount * 0.25})`,
      vivid: `saturate(${1 + amount * 0.6}) contrast(${1 + amount * 0.1})`,
      mono: `grayscale(${amount})`,
    };
    const preset = grade.querySelector(":checked").value;
    sample.style.filter = looks[preset];
    strength.disabled = preset === "natural";
    grade.querySelector("output").value = strength.disabled ? "Off" : strength.value + "%";
  }
  grade.addEventListener("input", previewColor);
  previewColor();
}
