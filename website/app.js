(() => {
  "use strict";

  document.documentElement.classList.add("js-ready");

  const prefersReducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  // 1. Scroll Reveal Choreography (IntersectionObserver)
  function initScrollReveal() {
    const items = document.querySelectorAll(".reveal-item");
    if (!items.length) return;

    if (prefersReducedMotion || !("IntersectionObserver" in window)) {
      items.forEach((el) => el.classList.add("is-visible"));
      return;
    }

    const observer = new IntersectionObserver(
      (entries, obs) => {
        entries.forEach((entry) => {
          if (entry.isIntersecting) {
            entry.target.classList.add("is-visible");
            obs.unobserve(entry.target);
          }
        });
      },
      { threshold: 0.12, rootMargin: "0px 0px -24px 0px" }
    );

    items.forEach((el) => observer.observe(el));
  }

  // 2. Mobile Navigation Drawer
  function initMobileNav() {
    const toggleBtn = document.getElementById("mobile-menu-toggle");
    const drawer = document.getElementById("mobile-nav-drawer");
    if (!toggleBtn || !drawer) return;

    function setOpen(open) {
      toggleBtn.setAttribute("aria-expanded", String(open));
      drawer.hidden = !open;
    }

    toggleBtn.addEventListener("click", () => {
      const isOpen = toggleBtn.getAttribute("aria-expanded") === "true";
      setOpen(!isOpen);
    });

    drawer.querySelectorAll("a").forEach((link) => {
      link.addEventListener("click", () => setOpen(false));
    });

    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape" && !drawer.hidden) {
        setOpen(false);
        toggleBtn.focus();
      }
    });
  }

  // 3. Hero Preview Mode Toggle & Package Install Tabs
  function initHeroControls() {
    const modeButtons = document.querySelectorAll("[data-hero-media]");
    const heroImg = document.getElementById("hero-showcase-img");
    const statusLabel = document.getElementById("hero-media-status-label");

    modeButtons.forEach((btn) => {
      btn.addEventListener("click", () => {
        const mode = btn.getAttribute("data-hero-media");
        modeButtons.forEach((other) => {
          const active = other === btn;
          other.classList.toggle("is-active", active);
          other.setAttribute("aria-pressed", String(active));
        });

        if (heroImg && statusLabel) {
          if (mode === "motion") {
            heroImg.src = "assets/demo.gif";
            heroImg.width = 960;
            heroImg.height = 600;
            heroImg.alt = "PhoneCam desktop window streaming live 60 FPS video capture";
            statusLabel.textContent = "Live Motion Capture (GIF)";
          } else {
            heroImg.src = "assets/hero-showcase.png";
            heroImg.width = 1600;
            heroImg.height = 900;
            heroImg.alt = "PhoneCam Studio desktop GPUI interface streaming live video alongside the Android Camera2 companion app";
            statusLabel.textContent = "Studio Showcase";
          }
        }
      });
    });

    const installData = {
      winget: {
        cmd: "winget install PhoneCam.PhoneCam",
        note: "Installs phonecam.exe, Win10/11 user-mode virtual cameras, ADB, and PhoneCam.apk. Manifest staged in packaging/winget."
      },
      scoop: {
        cmd: "scoop install https://raw.githubusercontent.com/primahagantha/phonecam/master/packaging/scoop/phonecam.json",
        note: "Installs the portable archive (phonecam.exe + phonecam-vcam-register.exe). Register VCam once as Administrator."
      },
      obtainium: {
        cmd: "https://github.com/primahagantha/phonecam",
        note: "Paste into Obtainium (Add App) or import packaging/obtainium.json to auto-select arm64-v8a, armeabi-v7a, or x86_64 APKs."
      }
    };

    const installTabs = document.querySelectorAll("[data-install]");
    const cmdText = document.getElementById("install-command-text");
    const noteText = document.getElementById("install-note-text");
    const copyBtn = document.getElementById("copy-install-btn");
    const copyLabel = document.getElementById("copy-install-label");
    let copyTimer = null;

    installTabs.forEach((tab) => {
      tab.addEventListener("click", () => {
        const key = tab.getAttribute("data-install");
        const entry = installData[key];
        if (!entry) return;

        installTabs.forEach((other) => {
          const selected = other === tab;
          other.classList.toggle("is-active", selected);
          other.setAttribute("aria-selected", String(selected));
        });

        if (cmdText) cmdText.textContent = entry.cmd;
        if (noteText) noteText.textContent = entry.note;
        if (copyBtn && copyLabel) {
          copyBtn.classList.remove("is-copied");
          copyLabel.textContent = "Copy";
        }
      });
    });

    if (copyBtn && cmdText && copyLabel) {
      copyBtn.addEventListener("click", async () => {
        const text = cmdText.textContent || "";
        try {
          if (navigator.clipboard && navigator.clipboard.writeText) {
            await navigator.clipboard.writeText(text);
          } else {
            const area = document.createElement("textarea");
            area.value = text;
            area.setAttribute("readonly", "");
            area.style.position = "absolute";
            area.style.left = "-9999px";
            document.body.appendChild(area);
            area.select();
            document.execCommand("copy");
            document.body.removeChild(area);
          }
          copyBtn.classList.add("is-copied");
          copyLabel.textContent = "Copied";
          clearTimeout(copyTimer);
          copyTimer = setTimeout(() => {
            copyBtn.classList.remove("is-copied");
            copyLabel.textContent = "Copy";
          }, 2000);
        } catch {
          copyLabel.textContent = "Select";
        }
      });
    }
  }

  // 4. Interactive Studio Lab Simulator
  function initStudioLab() {
    const resMap = {
      "4K": { dims: "3840x2160", maxFps: 30 },
      "1080p": { dims: "1920x1080", maxFps: 60 },
      "720p": { dims: "1280x720", maxFps: 60 },
      "480p": { dims: "854x480", maxFps: 60 }
    };

    const lutPresets = {
      natural: { label: "Natural", contrast: 0.08, saturate: 0.12, sepia: 0, hue: 0, brightness: 0.02, grayscale: 0 },
      warm: { label: "Warm Studio", contrast: 0.08, saturate: 0.22, sepia: 0.34, hue: -8, brightness: 0.04, grayscale: 0 },
      cool: { label: "Cool Corporate", contrast: 0.12, saturate: -0.1, sepia: 0, hue: 16, brightness: -0.02, grayscale: 0 },
      vibrant: { label: "Vibrant", contrast: 0.14, saturate: 0.56, sepia: 0, hue: -2, brightness: 0.03, grayscale: 0 },
      mono: { label: "Mono", contrast: 0.24, saturate: 0, sepia: 0, hue: 0, brightness: 0.02, grayscale: 1 }
    };

    const state = {
      res: "1080p",
      fps: 60,
      lut: "natural",
      lutStrength: 75,
      autoFrame: false,
      zoom: 1.0,
      trackingLocked: false,
      cappedNotice: false
    };

    const resBtns = document.querySelectorAll("[data-res]");
    const fpsBtns = document.querySelectorAll("[data-fps]");
    const lutBtns = document.querySelectorAll("[data-lut]");
    const lutSlider = document.getElementById("lab-lut-strength");
    const lutStrengthVal = document.getElementById("lab-lut-strength-val");
    const resVal = document.getElementById("lab-res-val");
    const fpsVal = document.getElementById("lab-fps-val");
    const lutName = document.getElementById("lab-lut-name");
    const streamReadout = document.getElementById("lab-stream-readout");
    const lutReadout = document.getElementById("lab-lut-readout");
    const capNoticeBar = document.getElementById("lab-cap-notice");
    const capNoticeText = document.getElementById("lab-notice-text");
    const previewImg = document.getElementById("lab-preview-img");
    const videoLayer = document.getElementById("lab-video-layer");
    const framingReticle = document.getElementById("lab-framing-reticle");
    const framingLabel = document.getElementById("lab-framing-label");
    const autoFrameToggle = document.getElementById("lab-autoframe-toggle");
    const resetFramingBtn = document.getElementById("lab-reset-framing");
    const lockIndicator = document.getElementById("lab-lock-indicator");

    const gestureCards = document.querySelectorAll("[data-gesture]");
    const gestureHud = document.getElementById("lab-gesture-hud");
    const holdRingCircle = document.getElementById("lab-hold-ring-circle");
    const gestureChipTitle = document.getElementById("lab-gesture-chip-title");
    const gestureChipSub = document.getElementById("lab-gesture-chip-sub");

    let holdTimeout = null;
    let hideHudTimeout = null;

    function renderLab() {
      const resInfo = resMap[state.res] || resMap["1080p"];
      const lutInfo = lutPresets[state.lut] || lutPresets.natural;
      const strength = state.lutStrength / 100;

      if (resVal) resVal.textContent = state.res;
      if (fpsVal) fpsVal.textContent = `${state.fps} fps`;
      if (lutName) lutName.textContent = lutInfo.label;
      if (lutStrengthVal) lutStrengthVal.textContent = `${state.lutStrength}%`;
      if (streamReadout) streamReadout.textContent = `${resInfo.dims} · ${state.fps} fps`;
      if (lutReadout) lutReadout.textContent = `LUT: ${lutInfo.label} (${state.lutStrength}%)`;

      resBtns.forEach((btn) => {
        const active = btn.getAttribute("data-res") === state.res;
        btn.classList.toggle("is-active", active);
        btn.setAttribute("aria-pressed", String(active));
      });

      fpsBtns.forEach((btn) => {
        const btnFps = Number(btn.getAttribute("data-fps"));
        const exceedsCap = btnFps > resInfo.maxFps;
        btn.disabled = exceedsCap;
        btn.setAttribute("aria-disabled", String(exceedsCap));
        const active = btnFps === state.fps;
        btn.classList.toggle("is-active", active);
        btn.setAttribute("aria-pressed", String(active));
      });

      lutBtns.forEach((btn) => {
        const active = btn.getAttribute("data-lut") === state.lut;
        btn.classList.toggle("is-active", active);
        btn.setAttribute("aria-pressed", String(active));
      });

      if (previewImg) {
        const contrast = 1 + lutInfo.contrast * strength;
        const saturate = 1 + lutInfo.saturate * strength;
        const sepia = lutInfo.sepia * strength;
        const hue = lutInfo.hue * strength;
        const brightness = 1 + lutInfo.brightness * strength;
        const grayscale = lutInfo.grayscale * strength;

        previewImg.style.filter = [
          `contrast(${contrast.toFixed(3)})`,
          `saturate(${saturate.toFixed(3)})`,
          `sepia(${sepia.toFixed(3)})`,
          `hue-rotate(${hue.toFixed(1)}deg)`,
          `brightness(${brightness.toFixed(3)})`,
          `grayscale(${grayscale.toFixed(3)})`
        ].join(" ");
      }

      if (autoFrameToggle) {
        autoFrameToggle.setAttribute("aria-checked", String(state.autoFrame));
      }

      const effectiveZoom = state.zoom > 1.0 ? state.zoom : state.autoFrame ? 1.42 : 1.0;
      if (videoLayer) {
        videoLayer.style.transform = `scale(${effectiveZoom.toFixed(2)})`;
      }

      if (framingReticle && framingLabel) {
        const showReticle = state.autoFrame || state.zoom > 1.0 || state.trackingLocked;
        framingReticle.hidden = !showReticle;
        const lockText = state.trackingLocked ? "LOCKED" : "ONE-EURO PTZ";
        framingLabel.textContent = `${lockText} · ${effectiveZoom.toFixed(2)}x`;
      }

      if (lockIndicator) {
        lockIndicator.textContent = state.trackingLocked ? "Tracking: Locked" : "Tracking: Unlocked";
      }

      if (capNoticeBar && capNoticeText) {
        capNoticeBar.classList.toggle("is-capped", state.cappedNotice);
        if (state.cappedNotice) {
          capNoticeText.textContent = "Sensor cap: 4K locks to 30 fps max. Switch to 1080p or 720p to run 60 fps.";
        } else {
          capNoticeText.textContent = `${state.res} at ${state.fps} fps active. GPUI preview and Virtual Camera share one openh264 decode.`;
        }
      }
    }

    resBtns.forEach((btn) => {
      btn.addEventListener("click", () => {
        const nextRes = btn.getAttribute("data-res");
        if (!resMap[nextRes]) return;
        state.res = nextRes;
        if (state.fps > resMap[nextRes].maxFps) {
          state.fps = resMap[nextRes].maxFps;
          state.cappedNotice = true;
        } else {
          state.cappedNotice = nextRes === "4K";
        }
        renderLab();
      });
    });

    fpsBtns.forEach((btn) => {
      btn.addEventListener("click", () => {
        const nextFps = Number(btn.getAttribute("data-fps"));
        const maxFps = resMap[state.res].maxFps;
        if (nextFps <= maxFps) {
          state.fps = nextFps;
          state.cappedNotice = state.res === "4K";
          renderLab();
        }
      });
    });

    lutBtns.forEach((btn) => {
      btn.addEventListener("click", () => {
        const nextLut = btn.getAttribute("data-lut");
        if (!lutPresets[nextLut]) return;
        state.lut = nextLut;
        if (state.lutStrength === 0 && lutSlider) {
          state.lutStrength = 75;
          lutSlider.value = "75";
        }
        renderLab();
      });
    });

    if (lutSlider) {
      lutSlider.addEventListener("input", () => {
        state.lutStrength = Number(lutSlider.value);
        renderLab();
      });
    }

    if (autoFrameToggle) {
      autoFrameToggle.addEventListener("click", () => {
        state.autoFrame = !state.autoFrame;
        if (!state.autoFrame && state.zoom === 1.42) {
          state.zoom = 1.0;
        }
        renderLab();
      });
    }

    if (resetFramingBtn) {
      resetFramingBtn.addEventListener("click", () => {
        state.autoFrame = false;
        state.zoom = 1.0;
        state.trackingLocked = false;
        renderLab();
      });
    }

    function triggerGesture(gestureKey, activeCard) {
      if (!gestureHud || !holdRingCircle || !gestureChipTitle || !gestureChipSub) return;

      clearTimeout(holdTimeout);
      clearTimeout(hideHudTimeout);
      gestureCards.forEach((c) => c.classList.remove("is-running"));
      activeCard.classList.add("is-running");

      const labels = {
        palm: { pending: "Hold Open Palm...", done: "Tracking Lock Toggled", sub: "500ms hold confirmed" },
        peace: { pending: "Hold Peace / V-Sign...", done: "Zoom Toggled", sub: "2.0x <-> 1.0x PTZ step" },
        thumbs: { pending: "Hold Thumbs Up...", done: "Studio Preset Confirmed", sub: "CoreThree trigger ready" },
        shaka: { pending: "Hold Shaka...", done: "Framing Reset (1.0x)", sub: "Centered (0.50, 0.50)" }
      };
      const meta = labels[gestureKey];
      if (!meta) return;

      gestureHud.hidden = false;
      gestureChipTitle.textContent = meta.pending;
      gestureChipSub.textContent = "Holding 0.5s debounce ring";

      holdRingCircle.style.transition = "none";
      holdRingCircle.style.strokeDashoffset = "113.1";
      // Force layout reflow so 500ms SVG stroke sweep runs cleanly on repeated clicks
      void holdRingCircle.getBoundingClientRect();

      const holdMs = prefersReducedMotion ? 10 : 500;
      holdRingCircle.style.transition = `stroke-dashoffset ${holdMs}ms linear`;
      holdRingCircle.style.strokeDashoffset = "0";

      holdTimeout = setTimeout(() => {
        activeCard.classList.remove("is-running");
        if (gestureKey === "palm") {
          state.trackingLocked = !state.trackingLocked;
          gestureChipTitle.textContent = state.trackingLocked ? "Tracking Locked" : "Tracking Unlocked";
          gestureChipSub.textContent = "Open Palm · 1500ms cooldown";
        } else if (gestureKey === "peace") {
          state.zoom = state.zoom >= 1.9 ? 1.0 : 2.0;
          state.autoFrame = state.zoom > 1.0;
          gestureChipTitle.textContent = state.zoom > 1.0 ? "2.0x Zoom Active" : "1.0x Wide Active";
          gestureChipSub.textContent = "Peace / V-Sign · One-Euro PTZ";
        } else if (gestureKey === "thumbs") {
          if (state.lutStrength === 0 && lutSlider) {
            state.lutStrength = 75;
            lutSlider.value = "75";
          }
          gestureChipTitle.textContent = meta.done;
          gestureChipSub.textContent = `LUT ${lutPresets[state.lut].label} at ${state.lutStrength}%`;
        } else if (gestureKey === "shaka") {
          state.zoom = 1.0;
          state.autoFrame = false;
          state.trackingLocked = false;
          gestureChipTitle.textContent = meta.done;
          gestureChipSub.textContent = meta.sub;
        }

        renderLab();
        hideHudTimeout = setTimeout(() => {
          gestureHud.hidden = true;
        }, 2400);
      }, holdMs);
    }

    gestureCards.forEach((card) => {
      card.addEventListener("click", () => {
        const key = card.getAttribute("data-gesture");
        triggerGesture(key, card);
      });
    });

    renderLab();
  }

  // 5. Motion Ads Theater Switcher & Graceful Fallback
  function initMotionAdsTheater() {
    const ads = {
      "16x9": {
        ratioClass: "ratio-16x9",
        mp4: "assets/ads/phonecam-ad-launch-16x9.mp4",
        gif: "assets/ads/phonecam-ad-launch-16x9.gif",
        width: 1280,
        height: 720,
        title: "Product Launch Promo (16:9)",
        desc: "1280x720 at 60 FPS H.264 showcase opening with the concentric optical lens reveal, live desktop and Android studio views, and direct feature specs.",
        spec: "1280x720 · 60 fps · MP4 / GIF",
        channel: "GitHub README, YouTube, Product Hunt"
      },
      "1x1": {
        ratioClass: "ratio-1x1",
        mp4: "assets/ads/phonecam-ad-social-1x1.mp4",
        gif: null,
        width: 1080,
        height: 1080,
        title: "Square Social Feed Ad (1:1)",
        desc: "1080x1080 square motion reel built for X, LinkedIn, and Reddit feeds highlighting 1080p60 USB/Wi-Fi streaming and zero watermarks.",
        spec: "1080x1080 · 30 fps · MP4",
        channel: "X, LinkedIn, Reddit"
      },
      "9x16": {
        ratioClass: "ratio-9x16",
        mp4: "assets/ads/phonecam-ad-vertical-9x16.mp4",
        gif: null,
        width: 720,
        height: 1280,
        title: "Vertical Reels & Shorts Ad (9:16)",
        desc: "720x1280 vertical promo pairing Android Camera2 companion capture with the Windows GPUI studio preview.",
        spec: "720x1280 · 30 fps · MP4",
        channel: "YouTube Shorts, Reels, TikTok"
      }
    };

    const tabs = document.querySelectorAll("[data-ad-format]");
    const shell = document.getElementById("ads-player-shell");
    const video = document.getElementById("ads-video-player");
    const source = document.getElementById("ads-video-source");
    const fallbackOverlay = document.getElementById("ads-fallback-overlay");
    const fallbackStatus = document.getElementById("ads-fallback-status");
    const metaTitle = document.getElementById("ads-meta-title");
    const metaDesc = document.getElementById("ads-meta-desc");
    const metaSpec = document.getElementById("ads-meta-spec");
    const metaChannel = document.getElementById("ads-meta-channel");
    const dlMp4 = document.getElementById("ads-download-mp4");
    const dlGif = document.getElementById("ads-download-gif");

    if (!shell || !video || !source) return;

    function showFallback(message) {
      if (!fallbackOverlay) return;
      fallbackOverlay.hidden = false;
      if (fallbackStatus && message) {
        fallbackStatus.textContent = message;
      }
    }

    function hideFallback() {
      if (fallbackOverlay) fallbackOverlay.hidden = true;
    }

    video.addEventListener("loadedmetadata", hideFallback);
    video.addEventListener("canplay", hideFallback);
    source.addEventListener("error", () => {
      showFallback("Clip awaiting copy into website/assets/ads/. Displaying live desktop capture demo.gif fallback.");
    });
    video.addEventListener("error", () => {
      showFallback("Clip awaiting copy into website/assets/ads/. Displaying live desktop capture demo.gif fallback.");
    });

    function probeClip(url) {
      if (!window.location.protocol.startsWith("http")) return;
      fetch(url, { method: "HEAD" })
        .then((res) => {
          if (!res.ok) {
            showFallback("Rendered MP4 clips not yet synced to website/assets/ads/. Showing live desktop capture demo.gif.");
          }
        })
        .catch(() => {
          showFallback("Unable to load MP4 clip directly. Showing live desktop capture demo.gif.");
        });
    }

    function selectFormat(key) {
      const cfg = ads[key];
      if (!cfg) return;

      tabs.forEach((t) => {
        const active = t.getAttribute("data-ad-format") === key;
        t.classList.toggle("is-active", active);
        t.setAttribute("aria-selected", String(active));
      });

      shell.classList.remove("ratio-16x9", "ratio-1x1", "ratio-9x16");
      shell.classList.add(cfg.ratioClass);
      video.width = cfg.width;
      video.height = cfg.height;
      hideFallback();
      source.src = cfg.mp4;
      video.load();
      probeClip(cfg.mp4);

      if (metaTitle) metaTitle.textContent = cfg.title;
      if (metaDesc) metaDesc.textContent = cfg.desc;
      if (metaSpec) metaSpec.textContent = cfg.spec;
      if (metaChannel) metaChannel.textContent = cfg.channel;
      if (dlMp4) dlMp4.href = cfg.mp4;
      if (dlGif) {
        dlGif.hidden = !cfg.gif;
        if (cfg.gif) dlGif.href = cfg.gif;
      }
    }

    tabs.forEach((tab) => {
      tab.addEventListener("click", () => {
        selectFormat(tab.getAttribute("data-ad-format"));
      });
    });

    probeClip(ads["16x9"].mp4);
  }

  // 6. Single-Decode Architecture Pipeline Inspector
  function initPipelineInspector() {
    const stages = [
      {
        kicker: "STAGE 01 · ANDROID CAPTURE",
        title: "Android Camera2 + Hardware MediaCodec",
        desc: "Captures YUV_420_888 sensor frames via Camera2 with dynamic StreamConfigurationMap probing and constrained 60 FPS AE ranges, hardware-encodes H.264 Annex-B bitstreams, and streams 16-bit PCM audio from AudioRecord through phonecam-android-core Rust JNI.",
        module: "apps/android + crates/phonecam-android-core",
        contract: "Role 2 Video (H.264) + Role 3 Audio (48 kHz PCM)"
      },
      {
        kicker: "STAGE 02 · UNIFIED TRANSPORT",
        title: "TCP 48721 & Automated USB ADB Reverse",
        desc: "Wi-Fi LAN (UDP 48720 beacon + 128-bit QR pairing) and USB (adb reverse tcp:48721 tcp:48721) share the identical TCP protocol with TCP_NODELAY, 256 KiB SO_RCVBUF, persistent 256-bit HMAC-SHA256 auth, and monotonic u64 replay nonces.",
        module: "crates/phonecam-protocol + crates/phonecam-core",
        contract: "24-byte video frame header + 3-packet bounded ingest"
      },
      {
        kicker: "STAGE 03 · SINGLE IN-PROCESS DECODE",
        title: "Single openh264 Decode + AVX2/SSE2 SIMD",
        desc: "phonecam.exe decodes each H.264 frame exactly once via openh264. When Labs effects are off, planar YUV writes directly to NV12 shared memory and premultiplied BGRA feeds GPUI. When LUTs, Auto-Framing, or Bokeh are enabled, bgra_to_nv12 maintains preview/output parity.",
        module: "crates/phonecam-media + crates/phonecam-app",
        contract: "Zero per-frame allocations on hot path"
      },
      {
        kicker: "STAGE 04 · SHARED MEMORY BUS",
        title: "68-Byte Packed Seqlock Framebus",
        desc: "Writes NV12 frames into the grow-only backing file at C:\\ProgramData\\PhoneCam\\framebuffer-v2.bin with magic 0x5043414D, odd/even seqlock fencing, and a 3.0-second fail-safe disconnect slate so consuming apps never lose the camera device mid-call.",
        module: "crates/phonecam-framebus",
        contract: "#[repr(C, packed)] 68-byte header + NV12 at offset 68"
      },
      {
        kicker: "STAGE 05 · USER-MODE VIRTUAL CAMERA",
        title: "Win10 DirectShow, Win11 Media Foundation & Linux v4l2",
        desc: "phonecam-vcam-register.exe auto-selects PhoneCamVirtualCamera.dll (Win11 MFCreateVirtualCamera inside svchost.exe) or PhoneCamDirectShowCam.dll (Win10 user-mode DirectShow COM filter). Linux experimental builds write NV12 to /dev/video10 via v4l2loopback.",
        module: "native/virtual-camera + native/directshow-camera",
        contract: "Exposes PhoneCam Camera to OBS, Zoom, Discord, Teams"
      }
    ];

    const nodes = document.querySelectorAll("[data-stage]");
    const kicker = document.getElementById("arch-stage-kicker");
    const title = document.getElementById("arch-stage-title");
    const desc = document.getElementById("arch-stage-desc");
    const mod = document.getElementById("arch-stage-module");
    const contract = document.getElementById("arch-stage-contract");
    const autoplayBtn = document.getElementById("arch-autoplay-btn");

    let currentIndex = 0;
    let timer = null;

    function selectStage(index) {
      const idx = ((index % stages.length) + stages.length) % stages.length;
      currentIndex = idx;
      const item = stages[idx];

      nodes.forEach((node) => {
        const active = Number(node.getAttribute("data-stage")) === idx;
        node.classList.toggle("is-active", active);
        node.setAttribute("aria-selected", String(active));
      });

      if (kicker) kicker.textContent = item.kicker;
      if (title) title.textContent = item.title;
      if (desc) desc.textContent = item.desc;
      if (mod) mod.textContent = item.module;
      if (contract) contract.textContent = item.contract;
    }

    function stopAutoplay() {
      if (timer) {
        clearInterval(timer);
        timer = null;
      }
      if (autoplayBtn) {
        autoplayBtn.setAttribute("aria-pressed", "false");
        autoplayBtn.textContent = "Step Through Pipeline";
      }
    }

    nodes.forEach((node) => {
      node.addEventListener("click", () => {
        stopAutoplay();
        selectStage(Number(node.getAttribute("data-stage")));
      });

      node.addEventListener("keydown", (event) => {
        if (event.key === "ArrowRight") {
          event.preventDefault();
          stopAutoplay();
          const next = (currentIndex + 1) % stages.length;
          selectStage(next);
          nodes[next].focus();
        } else if (event.key === "ArrowLeft") {
          event.preventDefault();
          stopAutoplay();
          const prev = (currentIndex - 1 + stages.length) % stages.length;
          selectStage(prev);
          nodes[prev].focus();
        }
      });
    });

    if (autoplayBtn) {
      autoplayBtn.addEventListener("click", () => {
        if (timer) {
          stopAutoplay();
          return;
        }
        autoplayBtn.setAttribute("aria-pressed", "true");
        autoplayBtn.textContent = "Pause Pipeline Walk";
        selectStage(currentIndex + 1);
        timer = setInterval(() => {
          selectStage(currentIndex + 1);
        }, 2200);
      });
    }

    selectStage(0);
  }

  // 7. Dynamic GitHub Latest Release Fetcher (with Loading & Error/Fallback States)
  function initReleaseFetcher() {
    const apiUrl = "https://api.github.com/repos/primahagantha/phonecam/releases/latest";
    const fallbackUrl = "https://github.com/primahagantha/phonecam/releases/latest";

    const navVerText = document.getElementById("nav-version-text");
    const heroMeta = document.getElementById("hero-release-meta");
    const heroWinCta = document.getElementById("hero-win-cta");
    const heroApkCta = document.getElementById("hero-apk-cta");

    const dlTag = document.getElementById("dl-release-tag");
    const dlLoading = document.getElementById("release-loading");
    const dlRefreshBtn = document.getElementById("dl-refresh-btn");
    const dlInstaller = document.getElementById("dl-win-installer");
    const dlInstallerMeta = document.getElementById("dl-win-installer-meta");
    const dlZip = document.getElementById("dl-win-zip");
    const dlZipMeta = document.getElementById("dl-win-zip-meta");
    const dlApk = document.getElementById("dl-android-apk");
    const dlApkMeta = document.getElementById("dl-android-apk-meta");
    const notesTitle = document.getElementById("release-notes-title");
    const notesDate = document.getElementById("release-notes-date");
    const notesList = document.getElementById("release-notes-list");

    function formatSize(bytes) {
      if (!bytes || typeof bytes !== "number") return "";
      return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
    }

    function extractReleaseHighlights(markdown) {
      if (!markdown || typeof markdown !== "string") return [];
      const lines = markdown.split(/\r?\n/);
      const bullets = [];
      for (const line of lines) {
        const trimmed = line.trim();
        if (trimmed.startsWith("- ") || trimmed.startsWith("* ")) {
          const clean = trimmed
            .slice(2)
            .replace(/`([^`]+)`/g, "$1")
            .replace(/\*\*([^*]+)\*\*/g, "$1")
            .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
            .trim();
          if (clean.length > 10) {
            bullets.push(clean);
          }
        }
        if (bullets.length >= 4) break;
      }
      return bullets;
    }

    async function fetchLatestRelease() {
      if (dlLoading) dlLoading.hidden = false;
      if (dlRefreshBtn) dlRefreshBtn.disabled = true;

      const controller = new AbortController();
      const timeoutId = setTimeout(() => controller.abort(), 7000);

      try {
        const res = await fetch(apiUrl, {
          headers: { Accept: "application/vnd.github+json" },
          signal: controller.signal
        });
        clearTimeout(timeoutId);

        if (!res.ok) {
          throw new Error(`GitHub API HTTP ${res.status}`);
        }

        const data = await res.json();
        const tag = typeof data.tag_name === "string" && data.tag_name ? data.tag_name : "v1.5.2";
        const assets = Array.isArray(data.assets) ? data.assets : [];

        const exeAsset = assets.find((a) => typeof a.name === "string" && /setup.*\.exe$/i.test(a.name))
          || assets.find((a) => typeof a.name === "string" && /\.exe$/i.test(a.name));
        const zipAsset = assets.find((a) => typeof a.name === "string" && /windows-x64\.zip$/i.test(a.name))
          || assets.find((a) => typeof a.name === "string" && /\.zip$/i.test(a.name));
        const apkAsset = assets.find((a) => typeof a.name === "string" && /^PhoneCam\.apk$/i.test(a.name))
          || assets.find((a) => typeof a.name === "string" && /\.apk$/i.test(a.name));

        const publishedLabel = data.published_at
          ? new Date(data.published_at).toLocaleDateString("en-US", { year: "numeric", month: "short", day: "numeric" })
          : "Latest release";

        if (navVerText) navVerText.textContent = tag;
        if (dlTag) dlTag.textContent = tag;
        if (notesTitle) notesTitle.textContent = `Release ${tag} Highlights`;
        if (notesDate) notesDate.textContent = `Published ${publishedLabel}`;

        if (heroWinCta) heroWinCta.href = exeAsset ? exeAsset.browser_download_url : (data.html_url || fallbackUrl);
        if (heroApkCta) heroApkCta.href = apkAsset ? apkAsset.browser_download_url : (data.html_url || fallbackUrl);

        if (heroMeta) {
          const exeSize = exeAsset ? ` (${formatSize(exeAsset.size)})` : "";
          heroMeta.textContent = `Latest GitHub Release: ${tag} · Published ${publishedLabel}${exeSize}`;
        }

        if (dlInstaller) dlInstaller.href = exeAsset ? exeAsset.browser_download_url : fallbackUrl;
        if (dlInstallerMeta && exeAsset) {
          dlInstallerMeta.textContent = `${exeAsset.name} · ${formatSize(exeAsset.size)}`;
        }

        if (dlZip) dlZip.href = zipAsset ? zipAsset.browser_download_url : fallbackUrl;
        if (dlZipMeta && zipAsset) {
          dlZipMeta.textContent = `${zipAsset.name} · ${formatSize(zipAsset.size)}`;
        }

        if (dlApk) dlApk.href = apkAsset ? apkAsset.browser_download_url : fallbackUrl;
        if (dlApkMeta && apkAsset) {
          dlApkMeta.textContent = `${apkAsset.name} · ${formatSize(apkAsset.size)}`;
        }

        const highlights = extractReleaseHighlights(data.body);
        if (notesList && highlights.length > 0) {
          notesList.replaceChildren();
          highlights.forEach((item) => {
            const li = document.createElement("li");
            li.textContent = item;
            notesList.appendChild(li);
          });
        }
      } catch {
        if (heroMeta) {
          heroMeta.textContent = "Showing v1.5.2 release links (GitHub API rate-limited or offline).";
        }
        if (notesDate) {
          notesDate.textContent = "Offline / cached release links";
        }
      } finally {
        clearTimeout(timeoutId);
        if (dlLoading) dlLoading.hidden = true;
        if (dlRefreshBtn) dlRefreshBtn.disabled = false;
      }
    }

    if (dlRefreshBtn) {
      dlRefreshBtn.addEventListener("click", fetchLatestRelease);
    }

    fetchLatestRelease();
  }

  initScrollReveal();
  initMobileNav();
  initHeroControls();
  initStudioLab();
  initMotionAdsTheater();
  initPipelineInspector();
  initReleaseFetcher();
})();
