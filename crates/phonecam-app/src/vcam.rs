//! The virtual camera registrar.
//!
//! `PhoneCamVirtualCamera.dll` is a Media Foundation COM server loaded by the
//! Windows Camera Frame Server, so it cannot be registered from inside this
//! process: the machine-wide CLSID key needs elevation, and
//! `MFCreateVirtualCamera` needs to run where the camera store lives. The
//! original C++ tree ships `phonecam-vcam-register.exe` for exactly that, and it
//! stays the tool of record.
//!
//! **`--status` is the check that answers the real question.** Running
//! `--register` and printing success only means the registrar did not error; the
//! camera can still be missing from the device list, because of a stale CLSID key
//! or a Frame Server that has not re-enumerated. A user then finds "PhoneCam
//! camera not found" in OBS from an installer that said it worked. So the app
//! asks `--status`, which exits non-zero unless the camera is actually
//! enumerable, and reports that rather than assuming.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The registrar tool, once located.
#[derive(Debug, Clone)]
pub struct Registrar {
    path: PathBuf,
}

/// Virtual camera backend detected on the host OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VcamBackend {
    MediaFoundation,
    DirectShow,
    V4l2Loopback,
    #[default]
    None,
}

impl VcamBackend {
    /// Human-readable backend label surfaced in the UI (`state.vcam.backend`).
    pub fn display_label(self) -> Option<&'static str> {
        match self {
            Self::MediaFoundation => Some("Media Foundation (Windows 11)"),
            Self::DirectShow => Some("DirectShow (Windows 10)"),
            Self::V4l2Loopback => Some("v4l2loopback (Linux)"),
            Self::None => None,
        }
    }

    fn parse_token(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "media_foundation" | "mediafoundation" | "mf" => Self::MediaFoundation,
            "directshow" | "dshow" => Self::DirectShow,
            "v4l2loopback" | "v4l2" => Self::V4l2Loopback,
            _ => Self::None,
        }
    }
}

/// Structured result parsed from `phonecam-vcam-register.exe --status` or Linux `v4l2loopback` probing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcamStatusReport {
    pub state: RegistrationState,
    pub backend: VcamBackend,
    pub preferred_backend: VcamBackend,
}

impl VcamStatusReport {
    /// Returns the display label for the active backend (falling back to the host's
    /// preferred backend when not yet registered so the UI still shows what backend will be used).
    pub fn backend_label(&self) -> Option<&'static str> {
        self.backend
            .display_label()
            .or_else(|| self.preferred_backend.display_label())
    }
}

/// Parses structured key-value lines emitted by `phonecam-vcam-register.exe --status`.
pub fn parse_status_output(success: bool, output: &str) -> VcamStatusReport {
    let mut backend = VcamBackend::None;
    let mut preferred_backend = VcamBackend::None;
    let mut installed_flag: Option<bool> = None;

    for line in output.lines() {
        let trimmed = line.trim();
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.split('#').next().unwrap_or("").trim();
        match key.as_str() {
            "backend" => backend = VcamBackend::parse_token(val),
            "preferred_backend" => preferred_backend = VcamBackend::parse_token(val),
            "installed" => {
                installed_flag = match val.to_ascii_lowercase().as_str() {
                    "yes" | "true" | "1" => Some(true),
                    "no" | "false" | "0" => Some(false),
                    _ => None,
                };
            }
            _ => {}
        }
    }

    let is_registered = installed_flag.unwrap_or(success) && success;
    let state = if is_registered {
        RegistrationState::Registered
    } else {
        RegistrationState::NotRegistered {
            detail: output.trim().to_string(),
        }
    };

    VcamStatusReport {
        state,
        backend,
        preferred_backend,
    }
}

/// Checks virtual camera status on the current OS (Windows registrar or Linux `v4l2loopback`).
pub fn check_host_vcam(exe_dir: Option<&Path>) -> VcamStatusReport {
    #[cfg(target_os = "linux")]
    {
        let _ = exe_dir;
        probe_linux_v4l2loopback()
    }

    #[cfg(windows)]
    {
        match Registrar::locate(exe_dir) {
            Some(registrar) => registrar.status_report(),
            None => VcamStatusReport {
                state: RegistrationState::Unavailable {
                    detail: "the virtual camera registrar was not found beside the app".into(),
                },
                backend: VcamBackend::None,
                preferred_backend: VcamBackend::None,
            },
        }
    }

    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        let _ = exe_dir;
        VcamStatusReport {
            state: RegistrationState::Unavailable {
                detail: "virtual camera registration is not supported on this platform".into(),
            },
            backend: VcamBackend::None,
            preferred_backend: VcamBackend::None,
        }
    }
}

#[cfg(target_os = "linux")]
fn probe_linux_v4l2loopback() -> VcamStatusReport {
    let module_loaded = Path::new("/sys/module/v4l2loopback").exists();
    let mut found_device: Option<PathBuf> = None;

    if let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("video"))
            .collect();
        names.sort();
        for name in names {
            let label = std::fs::read_to_string(format!("/sys/class/video4linux/{name}/name"))
                .unwrap_or_default();
            let dev_path = PathBuf::from(format!("/dev/{name}"));
            if !dev_path.exists() {
                continue;
            }
            let lower = label.to_ascii_lowercase();
            if lower.contains("phonecam")
                || lower.contains("v4l2loopback")
                || lower.contains("dummy")
            {
                found_device = Some(dev_path);
                break;
            }
            if found_device.is_none()
                && Path::new(&format!("/sys/devices/virtual/video4linux/{name}")).exists()
            {
                found_device = Some(dev_path);
            }
        }
    }

    if let Some(_dev) = found_device {
        VcamStatusReport {
            state: RegistrationState::Registered,
            backend: VcamBackend::V4l2Loopback,
            preferred_backend: VcamBackend::V4l2Loopback,
        }
    } else if module_loaded {
        VcamStatusReport {
            state: RegistrationState::NotRegistered {
                detail: "v4l2loopback kernel module is loaded, but no virtual /dev/video* device was found.".into(),
            },
            backend: VcamBackend::V4l2Loopback,
            preferred_backend: VcamBackend::V4l2Loopback,
        }
    } else {
        VcamStatusReport {
            state: RegistrationState::NotRegistered {
                detail: "v4l2loopback is not loaded. Run: sudo modprobe v4l2loopback exclusive_caps=1 card_label=\"PhoneCam Camera\"".into(),
            },
            backend: VcamBackend::V4l2Loopback,
            preferred_backend: VcamBackend::V4l2Loopback,
        }
    }
}

/// What `--status` said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationState {
    /// Registered and enumerable: other apps can select the camera.
    Registered,
    /// The tool ran but the camera is not there.
    NotRegistered { detail: String },
    /// The tool could not be found or run.
    Unavailable { detail: String },
}

impl RegistrationState {
    pub fn is_registered(&self) -> bool {
        matches!(self, Self::Registered)
    }
}

impl Registrar {
    /// Finds `phonecam-vcam-register.exe` beside the exe, or in the tree.
    ///
    /// CWD lookup is disabled by default to avoid untrusted binary planting;
    /// set `PHONECAM_ALLOW_CWD_VCAM=1` to opt in for local development.
    pub fn locate(exe_dir: Option<&Path>) -> Option<Self> {
        let allow_cwd = std::env::var("PHONECAM_ALLOW_CWD_VCAM")
            .ok()
            .is_some_and(|v| v.trim() == "1");
        let cwd = if allow_cwd {
            std::env::current_dir().ok()
        } else {
            None
        };
        Self::locate_with_roots(
            exe_dir,
            cwd.as_deref(),
            &[PathBuf::from(
                r"C:\Program Files\PhoneCam\phonecam-vcam-register.exe",
            )],
        )
    }

    fn locate_with_roots(
        exe_dir: Option<&Path>,
        current_dir: Option<&Path>,
        extra_candidates: &[PathBuf],
    ) -> Option<Self> {
        let mut candidates = Vec::new();
        if let Some(dir) = exe_dir {
            candidates.push(dir.join("phonecam-vcam-register.exe"));
            candidates.push(dir.join("resources").join("phonecam-vcam-register.exe"));
            if let Some(parent) = dir.parent() {
                candidates.push(
                    parent
                        .join("virtual-camera")
                        .join("phonecam-vcam-register.exe"),
                );
                candidates.push(
                    parent
                        .join("dist")
                        .join("unpacked")
                        .join("phonecam-vcam-register.exe"),
                );
                if let Some(grandparent) = parent.parent() {
                    candidates.push(
                        grandparent
                            .join("virtual-camera")
                            .join("phonecam-vcam-register.exe"),
                    );
                    candidates.push(
                        grandparent
                            .join("dist")
                            .join("unpacked")
                            .join("phonecam-vcam-register.exe"),
                    );
                    candidates.push(
                        grandparent
                            .join("target")
                            .join("vcam-build")
                            .join("bin")
                            .join("Release")
                            .join("phonecam-vcam-register.exe"),
                    );
                    candidates.push(
                        grandparent
                            .join("native")
                            .join("build")
                            .join("bin")
                            .join("Release")
                            .join("phonecam-vcam-register.exe"),
                    );
                }
            }
        }
        if let Some(cwd) = current_dir {
            candidates.push(
                cwd.join("dist")
                    .join("unpacked")
                    .join("phonecam-vcam-register.exe"),
            );
            candidates.push(
                cwd.join("target")
                    .join("vcam-build")
                    .join("bin")
                    .join("Release")
                    .join("phonecam-vcam-register.exe"),
            );
            candidates.push(
                cwd.join("native")
                    .join("build")
                    .join("bin")
                    .join("Release")
                    .join("phonecam-vcam-register.exe"),
            );
        }
        candidates.extend_from_slice(extra_candidates);
        candidates
            .into_iter()
            .find(|c| c.is_file())
            .map(|path| Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Asks whether the camera is registered **and enumerable**, returning both
    /// registration state and parsed backend metadata (`Media Foundation` vs `DirectShow`).
    pub fn status_report(&self) -> VcamStatusReport {
        match self.run(&["--status"]) {
            Ok((success, output)) => parse_status_output(success, &output),
            Err(detail) => VcamStatusReport {
                state: RegistrationState::Unavailable { detail },
                backend: VcamBackend::None,
                preferred_backend: VcamBackend::None,
            },
        }
    }

    /// Asks whether the camera is registered **and enumerable**.
    pub fn status(&self) -> RegistrationState {
        self.status_report().state
    }

    /// Registers the camera. Attempts direct execution first, then falls back to
    /// UAC elevation if administrative privileges are required.
    pub fn register(&self) -> Result<(), String> {
        match self.run(&["--register"]) {
            Ok((true, _)) => Ok(()),
            Ok((false, output)) => {
                if self.is_elevation_needed(&output) {
                    tracing::info!(
                        "virtual camera registration requires elevation, requesting UAC..."
                    );
                    self.run_elevated("--register")
                } else {
                    Err(output.trim().to_string())
                }
            }
            Err(e) => {
                if e.contains("elevation") || e.contains("740") {
                    tracing::info!(
                        "virtual camera registration process requires elevation, requesting UAC..."
                    );
                    self.run_elevated("--register")
                } else {
                    Err(e)
                }
            }
        }
    }

    /// Unregisters the camera (invokes `phonecam-vcam-register.exe --unregister`,
    /// which removes both the virtual camera entry and its HKLM/HKCU CLSID keys;
    /// requests UAC elevation if administrative privileges are required).
    pub fn unregister(&self) -> Result<(), String> {
        match self.run(&["--unregister"]) {
            Ok((true, _)) => Ok(()),
            Ok((false, output)) => {
                if self.is_elevation_needed(&output) {
                    tracing::info!(
                        "virtual camera unregistration requires elevation, requesting UAC..."
                    );
                    self.run_elevated("--unregister")
                } else {
                    Err(output.trim().to_string())
                }
            }
            Err(e) => {
                if e.contains("elevation") || e.contains("740") {
                    tracing::info!(
                        "virtual camera unregistration requires elevation, requesting UAC..."
                    );
                    self.run_elevated("--unregister")
                } else {
                    Err(e)
                }
            }
        }
    }

    fn is_elevation_needed(&self, output: &str) -> bool {
        let lower = output.to_lowercase();
        lower.contains("administrator")
            || lower.contains("access is denied")
            || lower.contains("elevation")
            || lower.contains("hkey_local_machine")
    }

    #[cfg(windows)]
    fn run_elevated(&self, arg: &str) -> Result<(), String> {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE};
        use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        use windows::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

        let path_w: Vec<u16> = self
            .path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let verb_w: Vec<u16> = std::ffi::OsStr::new("runas")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let arg_w: Vec<u16> = std::ffi::OsStr::new(arg)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let mut exec_info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb_w.as_ptr()),
            lpFile: PCWSTR(path_w.as_ptr()),
            lpParameters: PCWSTR(arg_w.as_ptr()),
            nShow: SW_HIDE.0 as i32,
            ..Default::default()
        };

        // SAFETY: `exec_info` contains valid null-terminated UTF-16 wide string pointers whose
        // underlying Vecs live across the ShellExecuteExW invocation.
        let status = unsafe { ShellExecuteExW(&mut exec_info) };
        if let Err(err) = status {
            if err.code() == ERROR_CANCELLED.to_hresult() {
                return Err("UAC elevation was declined by user.".into());
            }
            return Err(format!("UAC elevation failed: {err}"));
        }

        let h_process = exec_info.hProcess;
        if h_process.is_invalid() || h_process == HANDLE::default() {
            std::thread::sleep(Duration::from_millis(500));
            return match self.status() {
                RegistrationState::Registered => Ok(()),
                _ => {
                    Err("Elevated registration executed, but camera is not yet enumerable.".into())
                }
            };
        }

        // SAFETY: `h_process` is a valid process handle returned by ShellExecuteExW with SEE_MASK_NOCLOSEPROCESS.
        let wait_res = unsafe { WaitForSingleObject(h_process, 30_000) };
        let mut exit_code: u32 = 0;
        // SAFETY: `h_process` is valid and pointer to `exit_code` is aligned and writable.
        let code_res = unsafe { GetExitCodeProcess(h_process, &mut exit_code) };
        // SAFETY: We own `h_process` due to SEE_MASK_NOCLOSEPROCESS and must close it.
        unsafe {
            let _ = CloseHandle(h_process);
        }

        if wait_res.0 != 0 {
            return Err("Elevated registrar timed out waiting for completion.".into());
        }
        if code_res.is_err() || exit_code != 0 {
            return Err(format!(
                "Elevated registrar exited with error code {exit_code}"
            ));
        }

        Ok(())
    }

    #[cfg(not(windows))]
    fn run_elevated(&self, _arg: &str) -> Result<(), String> {
        Err("Elevation is only supported on Windows".into())
    }

    fn run(&self, args: &[&str]) -> Result<(bool, String), String> {
        use std::io::Read;

        let mut command = Command::new(&self.path);
        command
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }

        let mut child = command
            .spawn()
            .map_err(|e| format!("could not run the registrar: {e}"))?;

        // Drain stdout and stderr concurrently so large output cannot deadlock the child pipe.
        let stdout_handle = child.stdout.take().map(|mut out| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = out.read_to_end(&mut buf);
                buf
            })
        });
        let stderr_handle = child.stderr.take().map(|mut err| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = err.read_to_end(&mut buf);
                buf
            })
        });

        // The tool can block behind a UAC prompt, which no amount of waiting will
        // resolve; a bounded wait keeps the UI responsive, and killing/reaping
        // prevents orphaned processes on timeout.
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        if let Some(h) = stdout_handle {
                            let _ = h.join();
                        }
                        if let Some(h) = stderr_handle {
                            let _ = h.join();
                        }
                        return Err(
                            "the registrar did not answer in 15 s; it may be waiting for elevation"
                                .into(),
                        );
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stdout_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return Err(format!("could not read the registrar's output: {e}"));
                }
            }
        };

        let stdout_bytes = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr_bytes = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        let mut text = String::from_utf8_lossy(&stdout_bytes).to_string();
        text.push_str(&String::from_utf8_lossy(&stderr_bytes));
        Ok((status.success(), text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_tool_is_none_rather_than_a_fake_path() {
        let missing = Path::new(r"Z:\definitely\not\here");
        let found = Registrar::locate_with_roots(Some(missing), Some(missing), &[]);
        assert!(found.is_none(), "a missing registrar must not be invented");
    }

    #[test]
    fn locate_finds_dist_unpacked_and_program_files_with_exe_dir_first() {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("phonecam_vcam_test_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let dist_reg = root
            .join("dist")
            .join("unpacked")
            .join("phonecam-vcam-register.exe");
        std::fs::create_dir_all(dist_reg.parent().unwrap()).unwrap();
        std::fs::write(&dist_reg, b"").unwrap();

        let target_release = root.join("target").join("release");
        std::fs::create_dir_all(&target_release).unwrap();
        let from_grandparent = Registrar::locate_with_roots(Some(&target_release), None, &[])
            .expect("locate from ../../dist/unpacked");
        assert_eq!(
            from_grandparent.path().canonicalize().unwrap(),
            dist_reg.canonicalize().unwrap()
        );

        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let from_parent = Registrar::locate_with_roots(Some(&bin_dir), None, &[])
            .expect("locate from ../dist/unpacked");
        assert_eq!(
            from_parent.path().canonicalize().unwrap(),
            dist_reg.canonicalize().unwrap()
        );

        let from_cwd = Registrar::locate_with_roots(None, Some(&root), &[])
            .expect("locate from current_dir/dist/unpacked");
        assert_eq!(
            from_cwd.path().canonicalize().unwrap(),
            dist_reg.canonicalize().unwrap()
        );

        let exe_reg = target_release.join("phonecam-vcam-register.exe");
        std::fs::write(&exe_reg, b"").unwrap();
        let beside_exe = Registrar::locate_with_roots(Some(&target_release), Some(&root), &[])
            .expect("exe_dir stays highest priority");
        assert_eq!(
            beside_exe.path().canonicalize().unwrap(),
            exe_reg.canonicalize().unwrap()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn locate_falls_back_to_vcam_build_and_native_build_release_dirs() {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(100);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "phonecam_vcam_fallback_test_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);

        let target_release = root.join("target").join("release");
        std::fs::create_dir_all(&target_release).unwrap();

        let native_reg = root
            .join("native")
            .join("build")
            .join("bin")
            .join("Release")
            .join("phonecam-vcam-register.exe");
        std::fs::create_dir_all(native_reg.parent().unwrap()).unwrap();
        std::fs::write(&native_reg, b"").unwrap();

        let from_cwd_native = Registrar::locate_with_roots(None, Some(&root), &[])
            .expect("locate from cwd/native/build/bin/Release");
        assert_eq!(
            from_cwd_native.path().canonicalize().unwrap(),
            native_reg.canonicalize().unwrap()
        );

        let vcam_build_reg = root
            .join("target")
            .join("vcam-build")
            .join("bin")
            .join("Release")
            .join("phonecam-vcam-register.exe");
        std::fs::create_dir_all(vcam_build_reg.parent().unwrap()).unwrap();
        std::fs::write(&vcam_build_reg, b"").unwrap();

        let from_exe_vcam_build = Registrar::locate_with_roots(Some(&target_release), None, &[])
            .expect("locate from ../../target/vcam-build/bin/Release");
        assert_eq!(
            from_exe_vcam_build.path().canonicalize().unwrap(),
            vcam_build_reg.canonicalize().unwrap()
        );

        let from_cwd_vcam_build = Registrar::locate_with_roots(None, Some(&root), &[])
            .expect("locate from cwd/target/vcam-build/bin/Release");
        assert_eq!(
            from_cwd_vcam_build.path().canonicalize().unwrap(),
            vcam_build_reg.canonicalize().unwrap()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn registration_state_reports_what_it_knows() {
        assert!(RegistrationState::Registered.is_registered());
        assert!(!RegistrationState::NotRegistered { detail: "x".into() }.is_registered());
        assert!(!RegistrationState::Unavailable { detail: "x".into() }.is_registered());
    }

    #[test]
    fn a_status_failure_names_its_reason() {
        // The detail is what the UI shows, so it must not be dropped.
        let state = RegistrationState::NotRegistered {
            detail: "COM registration: ABSENT".into(),
        };
        match state {
            RegistrationState::NotRegistered { detail } => assert!(detail.contains("ABSENT")),
            other => panic!("expected NotRegistered, got {other:?}"),
        }
    }

    #[test]
    fn parse_status_output_extracts_media_foundation_and_directshow_backends() {
        let mf_out = "\
Virtual camera status check for 'PhoneCam Camera':
  backend: media_foundation
  preferred_backend: media_foundation
  installed: yes
  Device enumerable: YES
";
        let mf = parse_status_output(true, mf_out);
        assert!(mf.state.is_registered());
        assert_eq!(mf.backend, VcamBackend::MediaFoundation);
        assert_eq!(mf.backend_label(), Some("Media Foundation (Windows 11)"));

        let ds_out = "\
Virtual camera status check for 'PhoneCam Camera':
  backend: directshow
  preferred_backend: directshow
  installed: yes
  DirectShow capture filter: PRESENT
";
        let ds = parse_status_output(true, ds_out);
        assert!(ds.state.is_registered());
        assert_eq!(ds.backend, VcamBackend::DirectShow);
        assert_eq!(ds.backend_label(), Some("DirectShow (Windows 10)"));

        let missing_out = "\
Virtual camera status check for 'PhoneCam Camera':
  backend: none
  preferred_backend: directshow
  installed: no
";
        let missing = parse_status_output(false, missing_out);
        assert!(!missing.state.is_registered());
        assert_eq!(missing.backend, VcamBackend::None);
        assert_eq!(missing.preferred_backend, VcamBackend::DirectShow);
        assert_eq!(missing.backend_label(), Some("DirectShow (Windows 10)"));
    }
}
