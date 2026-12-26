# CamWisp migration

**Your phone. Your webcam. Effortlessly.**

CamWisp is the development name. The target repository is `primahagantha/camwisp`. Continue using [the current repository](https://github.com/primahagantha/phonecam) for downloads until cutover.

| Surface | Migration rule |
| --- | --- |
| Desktop | Install `camwisp.exe` and show CamWisp Camera. Verify that the old shortcut is replaced and that existing applications can select the device. |
| Installed data | Preserve the PhoneCam directory, paired device records, Android application ID, signing identity and camera CLSIDs. Never uninstall the Android app to resolve a signing mismatch. |
| Updates | Preserve release asset names for old clients. Verify hashes, installer upgrade, portable launch and APK update against the last public build. |
| Public identity | Keep the existing Pages path until the repository moves. Do not publish links to camwisp.app without domain ownership and HTTPS verification. |

## GitHub About at cutover

**Description**

CamWisp turns your Android phone into a webcam for Windows 10 and 11 over USB or Wi-Fi. Control focus and framing from your PC. Open-source Rust desktop app with local video effects.

**Homepage** `https://primahagantha.github.io/camwisp/` after the new Pages deployment returns HTTP 200.

**Topics** `android`, `webcam`, `virtual-camera`, `camera2`, `rust`, `gpui`, `windows`, `directshow`, `media-foundation`, `usb`, `wi-fi`, `computer-vision`

## Release checklist

- [ ] Run the offline test matrix and the physical compatibility matrix separately. Record skipped hardware cases.
- [ ] Validate signed artifacts in a private staging environment, including previous-version update checks and rollback.
- [ ] Obtain release approval before moving the repository. Update Cargo metadata, updater, package manifests, CI links, README, Pages, sitemap, canonical URLs, social previews and compatibility JSON together.
- [ ] Check llms.txt and GitHub About after cutover. The Pages build reads the latest stable release and checks all eight linked assets. After closing the gate, verify download sizes and URLs against that release. Keep historical benchmark labels unchanged.
- [ ] Test old download links and Pages bookmarks from a clean browser. Keep the old release available. Verify both old and new client discovery before announcing the transition.
- [ ] Close the release gate after the authorized release. Record the version, build hashes and any unsupported upgrade paths.
