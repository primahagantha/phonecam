//! adb: the USB transport.
//!
//! USB is not a second code path. The phone still dials `127.0.0.1:48721`, and
//! `adb reverse tcp:48721 tcp:48721` makes that loopback address reach this PC
//! (docs §2). That is the whole design: one connection path, two ways to make it
//! reachable.
//!
//! Two facts are reported separately and must never be collapsed (see
//! `usb_readiness` in the UI rules):
//!
//! * `adb_available` — the platform tools were found and can be run.
//! * `available` — a phone is actually on the cable.
//!
//! The shipped app read the second as the first, so a PC on Wi-Fi with no cable
//! told the user to install a tool it already had.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::Duration;

use phonecam_protocol::{StreamPhase, SERVICE_PORT};
use phonecam_ui::views::state::{FailureCode, UsbTetheringEndpoint};

use crate::runtime::Runtime;

#[cfg(windows)]
const ADB_EXE: &str = "adb.exe";
#[cfg(not(windows))]
const ADB_EXE: &str = "adb";

/// A phone listed by `adb devices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub model: String,
    /// `device`, `unauthorized`, `offline`, ...
    pub state: String,
}

impl AdbDevice {
    /// Whether this device is usable: present, and the user has approved the
    /// debugging key.
    pub fn is_ready(&self) -> bool {
        self.state == "device"
    }
}

/// Substrings (matched case-insensitively) that identify a Windows USB
/// tethering adapter description: the RNDIS gadget Windows installs for
/// Android USB tethering ("Remote NDIS based Internet Sharing Device",
/// "USB-Ethernet/RNDIS Gadget", ...), NCM gadgets, and CDC-ECM gadgets.
/// Plain "ethernet" is deliberately absent: physical NICs and virtual
/// Ethernet adapters carry that word and are not tethering.
pub const USB_TETHERING_NAME_PATTERNS: [&str; 10] = [
    "rndis",
    "remote ndis",
    "ncm",
    "usb ethernet",
    "usb-ethernet",
    "ethernet gadget",
    "usb-ecm",
    "usb ecm",
    "cdc-ecm",
    "cdc ecm",
];

/// Pure classifier: is this Windows adapter description a USB tethering
/// (RNDIS/NCM) gadget rather than Wi-Fi, a physical NIC, or a VPN adapter?
/// This is only an additional zero-ADB signal; it never feeds
/// `usb.available` or `adb_available`, whose meanings stay unchanged.
pub fn is_usb_tethering_adapter(name: &str) -> bool {
    let lower = name.to_lowercase();
    USB_TETHERING_NAME_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

/// Short TCP reachability probe: `true` when `addr` accepts a connection
/// within `timeout`. Pure socket check — no protocol bytes are sent, and no
/// adb process is spawned (the USB-tethering detection path must stay
/// adb-free). The connection is dropped immediately after connecting.
pub fn probe_tcp(addr: std::net::SocketAddr, timeout: Duration) -> bool {
    std::net::TcpStream::connect_timeout(&addr, timeout).is_ok()
}

/// The adb executable, once located.
#[derive(Debug, Clone)]
pub struct Adb {
    path: PathBuf,
}

impl Adb {
    /// Finds `adb`, or reports why it could not.
    ///
    /// The order matters: the copy shipped beside the exe is the one that matches
    /// this build, and a developer's PATH copy may be a different version.
    pub fn locate(exe_dir: Option<&std::path::Path>) -> Result<Self, String> {
        let cwd = std::env::current_dir().ok();
        Self::locate_in(exe_dir, cwd.as_deref())
    }

    fn locate_in(
        exe_dir: Option<&std::path::Path>,
        current_dir: Option<&std::path::Path>,
    ) -> Result<Self, String> {
        // 1. Explicit environment variable override takes precedence.
        if let Ok(env_path) = std::env::var("PHONECAM_ADB_PATH") {
            if !env_path.is_empty() {
                let candidate = PathBuf::from(env_path);
                if candidate.is_file() {
                    return Ok(Self { path: candidate });
                }
            }
        }

        let mut bundled_candidates: Vec<PathBuf> = Vec::new();
        let mut system_candidates: Vec<PathBuf> = Vec::new();

        if let Some(dir) = exe_dir {
            bundled_candidates.push(dir.join(ADB_EXE));
            bundled_candidates.push(dir.join("platform-tools").join(ADB_EXE));
            if let Some(parent) = dir.parent() {
                bundled_candidates.push(parent.join("dist").join("unpacked").join(ADB_EXE));
                if let Some(grandparent) = parent.parent() {
                    bundled_candidates
                        .push(grandparent.join("dist").join("unpacked").join(ADB_EXE));
                }
            }
        }

        if std::env::var_os("PHONECAM_ALLOW_CWD_ADB").is_some_and(|v| v == "1") {
            if let Some(cwd) = current_dir {
                bundled_candidates.push(cwd.join(ADB_EXE));
                bundled_candidates.push(cwd.join("dist").join("unpacked").join(ADB_EXE));
                bundled_candidates.push(cwd.join("platform-tools").join(ADB_EXE));
            }
        }

        #[cfg(windows)]
        {
            if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
                if !local_app_data.is_empty() {
                    system_candidates.push(
                        PathBuf::from(local_app_data)
                            .join("Android")
                            .join("Sdk")
                            .join("platform-tools")
                            .join(ADB_EXE),
                    );
                }
            }

            if let Ok(user_profile) = std::env::var("USERPROFILE") {
                if !user_profile.is_empty() {
                    system_candidates.push(
                        PathBuf::from(user_profile)
                            .join("AppData")
                            .join("Local")
                            .join("Android")
                            .join("Sdk")
                            .join("platform-tools")
                            .join(ADB_EXE),
                    );
                }
            }

            system_candidates.push(PathBuf::from(r"C:\Program Files\PhoneCam").join(ADB_EXE));
            system_candidates.push(PathBuf::from(r"C:\platform-tools").join(ADB_EXE));
        }

        #[cfg(not(windows))]
        {
            if let Ok(home) = std::env::var("HOME") {
                if !home.is_empty() {
                    system_candidates.push(
                        PathBuf::from(&home)
                            .join("Android")
                            .join("Sdk")
                            .join("platform-tools")
                            .join(ADB_EXE),
                    );
                    system_candidates.push(
                        PathBuf::from(&home)
                            .join("Library")
                            .join("Android")
                            .join("sdk")
                            .join("platform-tools")
                            .join(ADB_EXE),
                    );
                }
            }
            system_candidates.push(PathBuf::from("/usr/bin").join(ADB_EXE));
            system_candidates.push(PathBuf::from("/usr/local/bin").join(ADB_EXE));
        }

        for variable in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
            if let Ok(root) = std::env::var(variable) {
                if !root.is_empty() {
                    system_candidates
                        .push(PathBuf::from(root).join("platform-tools").join(ADB_EXE));
                }
            }
        }

        if let Ok(path) = std::env::var("PATH") {
            for entry in std::env::split_paths(&path) {
                system_candidates.push(entry.join(ADB_EXE));
            }
        }

        let first_bundled = bundled_candidates.into_iter().find(|p| p.is_file());
        let first_system = system_candidates.iter().find(|p| p.is_file()).cloned();

        // Avoid clobbering an already-running system ADB daemon (e.g. Android Studio /
        // Wireless Debugging session on 127.0.0.1:5037) if the bundled adb client has
        // a different server protocol version than the active daemon.
        if let Some(server_ver) = active_adb_server_version() {
            let bundled_matches = first_bundled
                .as_deref()
                .and_then(adb_client_protocol_version)
                .map(|v| v == server_ver)
                .unwrap_or(true);
            if !bundled_matches {
                if let Some(sys) = system_candidates
                    .into_iter()
                    .find(|p| p.is_file() && adb_client_protocol_version(p) == Some(server_ver))
                {
                    tracing::info!(
                        server_ver,
                        path = %sys.display(),
                        "active ADB server detected; using matching system adb to preserve existing connections"
                    );
                    return Ok(Self { path: sys });
                }
            }
        }

        if let Some(candidate) = first_bundled.or(first_system) {
            return Ok(Self { path: candidate });
        }

        Err("adb wasn't found. USB mode needs Android platform-tools installed.".into())
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Runs one adb command and returns its combined output.
    ///
    /// Drains stdout and stderr concurrently on reader threads so >4 KB output
    /// cannot deadlock the child process pipe while enforcing the timeout.
    fn run(&self, args: &[&str], timeout: Duration) -> Result<String, String> {
        use std::io::Read;

        let mut child = Command::new(&self.path)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags_no_window()
            .spawn()
            .map_err(|e| format!("could not run adb: {e}"))?;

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

        let deadline = std::time::Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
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
                        return Err(format!("adb {} timed out", args.join(" ")));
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
                    return Err(format!("adb failed: {e}"));
                }
            }
        }

        let stdout_bytes = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr_bytes = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        let mut text = String::from_utf8_lossy(&stdout_bytes).to_string();
        text.push_str(&String::from_utf8_lossy(&stderr_bytes));
        Ok(text)
    }

    fn run_for_serial(
        &self,
        serial: Option<&str>,
        args: &[&str],
        timeout: Duration,
    ) -> Result<String, String> {
        let full_args = build_serial_args(serial, args);
        self.run(&full_args, timeout)
    }

    /// Restarts the local ADB server daemon.
    pub fn restart_server(&self) -> Result<(), String> {
        let _ = self.run(&["kill-server"], Duration::from_secs(8))?;
        let output = self.run(&["start-server"], Duration::from_secs(15))?;
        let lowered = output.to_lowercase();
        if lowered.contains("error") || lowered.contains("cannot") || lowered.contains("failed") {
            return Err(output.trim().to_string());
        }
        Ok(())
    }

    /// Pairs with an Android 11+ Wireless Debugging endpoint (`adb pair <addr> <code>`).
    pub fn pair(&self, addr: &str, code: &str) -> Result<String, String> {
        let addr = validate_adb_arg(addr, "pairing address")?;
        let code = validate_adb_arg(code, "pairing code")?;
        let output = self.run(&["pair", addr, code], Duration::from_secs(15))?;
        let trimmed = output.trim().to_string();
        let lowered = trimmed.to_lowercase();
        if lowered.contains("successfully paired") {
            return Ok(trimmed);
        }
        if lowered.contains("failed")
            || lowered.contains("error")
            || lowered.contains("cannot")
            || lowered.contains("invalid")
            || lowered.contains("unable")
        {
            return Err(if trimmed.is_empty() {
                "ADB wireless pairing failed".into()
            } else {
                trimmed
            });
        }
        Ok(trimmed)
    }

    /// Connects to a Wireless Debugging or network ADB endpoint (`adb connect <addr>`).
    pub fn connect(&self, addr: &str) -> Result<String, String> {
        let addr = validate_adb_arg(addr, "device address")?;
        let output = self.run(&["connect", addr], Duration::from_secs(10))?;
        let trimmed = output.trim().to_string();
        let lowered = trimmed.to_lowercase();
        if lowered.contains("failed")
            || lowered.contains("cannot")
            || lowered.contains("unable")
            || lowered.contains("error")
            || lowered.contains("refused")
        {
            return Err(if trimmed.is_empty() {
                format!("Could not connect to {addr}")
            } else {
                trimmed
            });
        }
        if lowered.contains("connected to") || lowered.contains("already connected") {
            return Ok(trimmed);
        }
        Err(if trimmed.is_empty() {
            format!("Could not connect to {addr}")
        } else {
            trimmed
        })
    }

    /// Disconnects a network/wireless ADB endpoint (`adb disconnect <addr>`).
    pub fn disconnect(&self, addr: &str) -> Result<String, String> {
        let addr = validate_adb_arg(addr, "device address")?;
        let output = self.run(&["disconnect", addr], Duration::from_secs(8))?;
        let trimmed = output.trim().to_string();
        let lowered = trimmed.to_lowercase();
        if lowered.contains("error") || lowered.contains("cannot") || lowered.contains("no such") {
            return Err(trimmed);
        }
        Ok(trimmed)
    }

    /// Requests ADB to reconnect offline devices (`adb reconnect offline`).
    pub fn reconnect_offline(&self) -> Result<String, String> {
        let output = self.run(&["reconnect", "offline"], Duration::from_secs(10))?;
        let trimmed = output.trim().to_string();
        let lowered = trimmed.to_lowercase();
        if lowered.contains("error") || lowered.contains("cannot") || lowered.contains("failed") {
            return Err(trimmed);
        }
        Ok(trimmed)
    }

    /// Discovers Wireless Debugging endpoints advertised over mDNS (`adb mdns services`).
    pub fn mdns_services(&self) -> Result<String, String> {
        let output = self.run(&["mdns", "services"], Duration::from_secs(6))?;
        let trimmed = output.trim().to_string();
        let lowered = trimmed.to_lowercase();
        if lowered.contains("error") || lowered.contains("cannot") {
            return Err(trimmed);
        }
        Ok(trimmed)
    }

    /// Lists the phones on the cable.
    pub fn devices(&self) -> Result<Vec<AdbDevice>, String> {
        let output = self.run(&["devices", "-l"], Duration::from_secs(8))?;
        Ok(parse_devices(&output))
    }

    /// Opens the tunnel the phone dials through.
    pub fn enable_reverse(&self, port: u16, serial: Option<&str>) -> Result<(), String> {
        let spec = format!("tcp:{port}");
        let output =
            self.run_for_serial(serial, &["reverse", &spec, &spec], Duration::from_secs(8))?;
        // adb reports most failures on stdout, and the two commands that matter
        // here phrase them differently.
        let lowered = output.to_lowercase();
        if lowered.contains("error") || lowered.contains("cannot") {
            // Self-healing: if reverse failed (e.g. stale tunnel or port conflict),
            // remove any stale reverse for this port and retry once.
            let _ = self.disable_reverse(port, serial);
            let retry_output =
                self.run_for_serial(serial, &["reverse", &spec, &spec], Duration::from_secs(8))?;
            let retry_lowered = retry_output.to_lowercase();
            if retry_lowered.contains("error") || retry_lowered.contains("cannot") {
                return Err(retry_output.trim().to_string());
            }
        }
        Ok(())
    }

    pub fn disable_reverse(&self, port: u16, serial: Option<&str>) -> Result<(), String> {
        let spec = format!("tcp:{port}");
        self.run_for_serial(
            serial,
            &["reverse", "--remove", &spec],
            Duration::from_secs(8),
        )
        .map(|_| ())
    }

    /// Whether a reverse tunnel for `port` is already open.
    pub fn is_reverse_active(&self, port: u16, serial: Option<&str>) -> bool {
        let spec = format!("tcp:{port}");
        self.run_for_serial(serial, &["reverse", "--list"], Duration::from_secs(8))
            .map(|output| output.contains(&spec))
            .unwrap_or(false)
    }

    /// Starts the phone's stream service, pointing it at the tunnel.
    ///
    /// The debug package is tried first because a development build installs
    /// alongside the release one, and only one of them is running.
    pub fn start_phone_session(&self, port: u16, serial: Option<&str>) -> Result<(), String> {
        let mut last_error = String::from("no PhoneCam package answered");

        for package in ["com.phonecam.camera.debug", "com.phonecam.camera"] {
            if !self.is_package_installed(package, serial) {
                continue;
            }

            let component = build_service_component(package);
            let port_text = port.to_string();
            let mut output = self.run_for_serial(
                serial,
                &[
                    "shell",
                    "am",
                    "start-foreground-service",
                    "-n",
                    &component,
                    "-a",
                    "com.phonecam.camera.action.CONNECT_MANUAL",
                    "--es",
                    "host",
                    "127.0.0.1",
                    "--ei",
                    "port",
                    &port_text,
                ],
                Duration::from_secs(10),
            )?;

            if is_service_not_exported(&output) {
                // Release APKs keep CameraStreamService non-exported for security.
                // Launch the exported MainActivity so the phone opens PhoneCam over the USB tunnel.
                let activity = build_activity_component(package);
                let act_out = self.run_for_serial(
                    serial,
                    &["shell", "am", "start", "-n", &activity],
                    Duration::from_secs(10),
                )?;
                if !act_out.contains("Error") && !act_out.contains("Exception") {
                    return Ok(());
                }
                last_error = act_out.trim().to_string();
                continue;
            }

            if is_foreground_service_not_found(&output) {
                let activity = build_activity_component(package);
                let _ = self.run_for_serial(
                    serial,
                    &["shell", "am", "start", "-n", &activity],
                    Duration::from_secs(10),
                );
                std::thread::sleep(Duration::from_millis(500));
                output = self.run_for_serial(
                    serial,
                    &[
                        "shell",
                        "am",
                        "start-foreground-service",
                        "-n",
                        &component,
                        "-a",
                        "com.phonecam.camera.action.CONNECT_MANUAL",
                        "--es",
                        "host",
                        "127.0.0.1",
                        "--ei",
                        "port",
                        &port_text,
                    ],
                    Duration::from_secs(10),
                )?;
            }

            // Capitalised here, unlike `enable_reverse`: the two adb surfaces
            // word their failures differently and both spellings are real.
            if !output.contains("Error") && !output.contains("Exception") {
                return Ok(());
            }
            if is_foreground_service_not_found(&output) {
                last_error = String::from("PhoneCam app could not be started in background. Please open PhoneCam on your phone and try again.");
            } else {
                last_error = output.trim().to_string();
            }
        }

        Err(last_error)
    }

    /// Checks whether a specific package is installed on the device via `pm path`.
    pub fn is_package_installed(&self, package: &str, serial: Option<&str>) -> bool {
        if let Ok(output) = self.run_for_serial(
            serial,
            &["shell", "pm", "path", package],
            Duration::from_secs(4),
        ) {
            is_pm_path_installed(&output)
        } else {
            false
        }
    }

    /// Checks whether the PhoneCam app (or debug build) is installed on the device.
    pub fn is_app_installed(&self, serial: Option<&str>) -> bool {
        for package in ["com.phonecam.camera", "com.phonecam.camera.debug"] {
            if self.is_package_installed(package, serial) {
                return true;
            }
        }
        false
    }

    /// Installs a PhoneCam APK file onto the target device (replacing existing install).
    pub fn install_apk(&self, apk_path: &Path, serial: Option<&str>) -> Result<(), String> {
        let apk_str = apk_path
            .to_str()
            .ok_or_else(|| "invalid APK path".to_string())?;
        let output = self.run_for_serial(
            serial,
            &["install", "-r", "-d", apk_str],
            Duration::from_secs(60),
        )?;
        if output.contains("Success") {
            Ok(())
        } else {
            Err(output.trim().to_string())
        }
    }

    /// Performs a clean `adb install <apk>` (used after uninstalling an incompatible signature).
    pub fn install_apk_clean(&self, apk_path: &Path, serial: Option<&str>) -> Result<(), String> {
        let apk_str = apk_path
            .to_str()
            .ok_or_else(|| "invalid APK path".to_string())?;
        let output = self.run_for_serial(serial, &["install", apk_str], Duration::from_secs(60))?;
        if output.contains("Success") {
            Ok(())
        } else {
            Err(output.trim().to_string())
        }
    }

    /// Uninstalls an Android package from the target device via `adb uninstall <package>`.
    pub fn uninstall_package(&self, package: &str, serial: Option<&str>) -> Result<(), String> {
        let output =
            self.run_for_serial(serial, &["uninstall", package], Duration::from_secs(30))?;
        if output.contains("Success") || output.to_lowercase().contains("unknown package") {
            Ok(())
        } else {
            Err(output.trim().to_string())
        }
    }
}

fn validate_adb_arg<'a>(value: &'a str, label: &str) -> Result<&'a str, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} cannot be empty"));
    }
    if trimmed.starts_with('-') {
        return Err(format!("{label} cannot start with '-'"));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("{label} cannot contain whitespace"));
    }
    Ok(trimmed)
}

fn adb_server_port() -> u16 {
    std::env::var("ANDROID_ADB_SERVER_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(5037)
}

/// Queries an already-running local ADB daemon's protocol version without spawning `adb.exe`.
pub fn active_adb_server_version() -> Option<u32> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};

    let addr = SocketAddr::from(([127, 0, 0, 1], adb_server_port()));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(80)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(80)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(80)));
    stream.write_all(b"000chost:version").ok()?;
    let mut resp = [0u8; 16];
    let n = stream.read(&mut resp).ok()?;
    let text = std::str::from_utf8(&resp[..n]).ok()?;
    let hex = text.strip_prefix("OKAY0004")?;
    u32::from_str_radix(hex.get(..4)?, 16).ok()
}

/// Handle for the scoped tokio track-devices task (blueprint §4.4 PR-3).
///
/// One persistent `host:track-devices` connection to the local ADB server,
/// owned by a single `current_thread` tokio runtime living on a dedicated
/// thread. The server answers `OKAY`, then pushes the device list as
/// repeated 4-hex-length-framed payloads — once immediately, then on every
/// change — so one connection replaces a subprocess `adb devices` spawn
/// per poll. The `-l` variant is tried first because its payload carries
/// the same `model:` field [`parse_devices`] reads from `devices -l`; a
/// server that rejects it with `FAIL` gets a fresh connection with the
/// plain service.
///
/// Tokio is confined to this connection: the decoded device lists are
/// handed to the synchronous caller through `on_devices`, no
/// `parking_lot` guard is ever held across an `.await`, and dropping (or
/// [`TrackDevicesHandle::shutdown`]-ing) the handle signals the task over
/// a `watch` channel and joins its thread.
pub struct TrackDevicesHandle {
    shutdown: tokio::sync::watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TrackDevicesHandle {
    /// Starts the track-devices task against
    /// `127.0.0.1:<ANDROID_ADB_SERVER_PORT|5037>`, invoking `on_devices`
    /// with each pushed device list. Reconnect backoff after a failed
    /// connect is 2 s, as on the std-thread path this replaces.
    pub fn spawn<F>(on_devices: F) -> Result<Self, String>
    where
        F: Fn(Vec<AdbDevice>) + Send + 'static,
    {
        Self::spawn_at(
            std::net::SocketAddr::from(([127, 0, 0, 1], adb_server_port())),
            Duration::from_millis(2_000),
            on_devices,
        )
    }

    fn spawn_at<F>(
        addr: std::net::SocketAddr,
        reconnect_backoff: Duration,
        on_devices: F,
    ) -> Result<Self, String>
    where
        F: Fn(Vec<AdbDevice>) + Send + 'static,
    {
        // `io-util`/`macros` are deliberately not enabled: the features are
        // rt/net/time/sync only, so I/O here goes through poll-based helpers.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .map_err(|e| format!("could not build track-devices runtime: {e}"))?;
        let (shutdown, shutdown_rx) = tokio::sync::watch::channel(false);
        let thread = std::thread::Builder::new()
            .name("phonecam-adb-track".to_string())
            .spawn(move || {
                runtime.block_on(run_track_devices(
                    addr,
                    reconnect_backoff,
                    shutdown_rx,
                    on_devices,
                ));
            })
            .map_err(|e| format!("could not start track-devices thread: {e}"))?;
        Ok(Self {
            shutdown,
            thread: Some(thread),
        })
    }

    /// Signals the task to stop and joins its thread. Idempotent.
    pub fn shutdown(&mut self) {
        // The only value ever sent is `true`, so any `changed()` wakeup in
        // the task means shutdown.
        let _ = self.shutdown.send(true);
        if let Some(thread) = self.thread.take() {
            // Drop-without-stop from inside the track thread itself (last Arc
            // released during on_devices) would self-join and deadlock; detach
            // instead — the shutdown signal above ends the loop promptly.
            if thread.thread().id() == std::thread::current().id() {
                drop(thread);
            } else {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for TrackDevicesHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Races `fut` against the shutdown watch: `Some(output)` if `fut`
/// finishes first, `None` on shutdown. Hand-rolled with `poll_fn` because
/// the `macros` feature (and with it `tokio::select!`) stays disabled.
/// The losing future is dropped, which is exactly the cancellation the
/// connect/read/sleep points above want. The only value ever sent on the
/// watch is `true`, and a dropped sender also lands here as `None`.
async fn race_shutdown<Fut>(
    shutdown: &mut tokio::sync::watch::Receiver<bool>,
    fut: Fut,
) -> Option<Fut::Output>
where
    Fut: std::future::Future,
{
    use std::future::Future;
    let mut fut = Box::pin(fut);
    let mut changed = Box::pin(shutdown.changed());
    std::future::poll_fn(|cx| {
        if changed.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(None);
        }
        match fut.as_mut().poll(cx) {
            std::task::Poll::Ready(output) => std::task::Poll::Ready(Some(output)),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    })
    .await
}

/// The connect/read/reconnect loop from the std-thread reader, on async I/O.
///
/// Semantics preserved exactly: `-l` first, plain fallback; a read error
/// keeps the caller's last known list and reconnects immediately; a failed
/// connect backs off (`reconnect_backoff`) and warns once per outage
/// episode because the server may only come up after the caller's
/// subprocess fallback poll starts it — until the first successful
/// connect, only the caller's `poll_usb` fallback may spawn `adb devices`.
async fn run_track_devices<F>(
    addr: std::net::SocketAddr,
    reconnect_backoff: Duration,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    on_devices: F,
) where
    F: Fn(Vec<AdbDevice>),
{
    let mut established = false;
    let mut outage_warned = false;
    loop {
        if *shutdown.borrow() {
            return;
        }
        let Some(connect) = race_shutdown(&mut shutdown, connect_track_devices(addr)).await else {
            return;
        };
        match connect {
            Ok(mut stream) => {
                established = true;
                outage_warned = false;
                tracing::info!("adb track-devices connected; USB device updates are push-based");
                loop {
                    let Some(next) =
                        race_shutdown(&mut shutdown, read_frame_async(&mut stream)).await
                    else {
                        return;
                    };
                    match next {
                        Ok(payload) => {
                            let devices = parse_devices(&String::from_utf8_lossy(&payload));
                            // Synchronous publish between awaits: nothing is
                            // held across the next `.await`, and the callback
                            // releases its locks before calling back in.
                            on_devices(devices);
                        }
                        Err(error) => {
                            tracing::warn!(
                                "adb track-devices connection lost ({error}); reconnecting, keeping last known device list"
                            );
                            break;
                        }
                    }
                }
            }
            Err(error) => {
                if !outage_warned {
                    outage_warned = true;
                    if !established {
                        tracing::warn!(
                            "adb server unreachable for track-devices ({error}); subprocess fallback until it connects"
                        );
                    } else {
                        tracing::warn!("adb track-devices reconnect failed ({error}); retrying");
                    }
                }
                if race_shutdown(&mut shutdown, tokio::time::sleep(reconnect_backoff))
                    .await
                    .is_none()
                {
                    return;
                }
            }
        }
    }
}

/// Connects with `host:track-devices-l`, falling back to `host:track-devices`.
async fn connect_track_devices(
    addr: std::net::SocketAddr,
) -> Result<tokio::net::TcpStream, String> {
    match connect_service_async(addr, "host:track-devices-l").await {
        Ok(stream) => Ok(stream),
        Err(long_error) => match connect_service_async(addr, "host:track-devices").await {
            Ok(stream) => Ok(stream),
            Err(plain_error) => Err(format!("{long_error}; {plain_error}")),
        },
    }
}

async fn connect_service_async(
    addr: std::net::SocketAddr,
    service: &str,
) -> Result<tokio::net::TcpStream, String> {
    let connecting = tokio::net::TcpStream::connect(addr);
    let mut stream = match tokio::time::timeout(Duration::from_millis(1_000), connecting).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(e)) => return Err(format!("adb server at {addr} unreachable: {e}")),
        Err(_) => {
            return Err(format!(
                "adb server at {addr} unreachable: timed out after 1000ms"
            ));
        }
    };
    let _ = stream.set_nodelay(true);
    write_all_async(
        &mut stream,
        format!("{:04x}{service}", service.len()).as_bytes(),
    )
    .await?;
    let mut status = [0u8; 4];
    read_exact_async(&mut stream, &mut status)
        .await
        .map_err(|e| format!("adb server closed during {service}: {e}"))?;
    if status != *b"OKAY" {
        // `FAIL` is followed by one framed reason, then the server closes.
        let reason = read_frame_async(&mut stream).await.unwrap_or_default();
        return Err(format!(
            "adb server rejected {service}: {}",
            String::from_utf8_lossy(&reason).trim()
        ));
    }
    Ok(stream)
}

/// Writes all of `bytes`, polling the stream directly (no `io-util` feature).
async fn write_all_async(stream: &mut tokio::net::TcpStream, bytes: &[u8]) -> Result<(), String> {
    use tokio::io::AsyncWrite;
    let mut written = 0;
    while written < bytes.len() {
        let n = std::future::poll_fn(|cx| {
            std::pin::Pin::new(&mut *stream).poll_write(cx, &bytes[written..])
        })
        .await
        .map_err(|e| format!("could not write to adb server: {e}"))?;
        if n == 0 {
            return Err("could not write to adb server: connection closed".to_string());
        }
        written += n;
    }
    Ok(())
}

/// Reads exactly `buf.len()` bytes, or errors on EOF before the buffer fills.
async fn read_exact_async(
    stream: &mut tokio::net::TcpStream,
    buf: &mut [u8],
) -> Result<(), String> {
    use tokio::io::AsyncRead;
    let mut filled = 0;
    while filled < buf.len() {
        let n = std::future::poll_fn(|cx| {
            let mut read_buf = tokio::io::ReadBuf::new(&mut buf[filled..]);
            match std::pin::Pin::new(&mut *stream).poll_read(cx, &mut read_buf) {
                std::task::Poll::Ready(Ok(())) => {
                    std::task::Poll::Ready(Ok(read_buf.filled().len()))
                }
                std::task::Poll::Ready(Err(e)) => std::task::Poll::Ready(Err(e)),
                std::task::Poll::Pending => std::task::Poll::Pending,
            }
        })
        .await
        .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("unexpected end of file".to_string());
        }
        filled += n;
    }
    Ok(())
}

/// Reads one ADB framed payload (4-hex length plus that many bytes).
async fn read_frame_async(stream: &mut tokio::net::TcpStream) -> Result<Vec<u8>, String> {
    let mut header = [0u8; 4];
    read_exact_async(stream, &mut header)
        .await
        .map_err(|e| format!("adb server frame truncated: {e}"))?;
    let len = parse_frame_header(&header)?;
    let mut payload = vec![0u8; len];
    read_exact_async(stream, &mut payload)
        .await
        .map_err(|e| format!("adb server frame truncated: {e}"))?;
    Ok(payload)
}

/// Parses a 4-hex-digit ADB frame header, rejecting absurd payload sizes.
fn parse_frame_header(header: &[u8; 4]) -> Result<usize, String> {
    let header = std::str::from_utf8(header)
        .map_err(|_| "adb server frame header is not text".to_string())?;
    let len = usize::from_str_radix(header, 16)
        .map_err(|_| format!("adb server frame header is not hex: {header}"))?;
    if len > 1_000_000 {
        return Err(format!("adb server frame too large: {len}"));
    }
    Ok(len)
}

/// Writes one ADB host-service request: 4-hex length prefix plus service name.
///
/// Retained for the synchronous framing tests; the async path writes the
/// same bytes via `write_all_async`.
#[cfg(test)]
fn write_service_frame<W: std::io::Write>(writer: &mut W, service: &str) -> Result<(), String> {
    writer
        .write_all(format!("{:04x}{service}", service.len()).as_bytes())
        .map_err(|e| format!("could not write to adb server: {e}"))
}

/// Reads one ADB framed payload (4-hex length plus that many bytes).
///
/// Retained for the synchronous framing tests; the async path above shares
/// [`parse_frame_header`] with it.
#[cfg(test)]
fn read_frame<R: std::io::Read>(reader: &mut R) -> Result<Vec<u8>, String> {
    let mut header = [0u8; 4];
    reader
        .read_exact(&mut header)
        .map_err(|e| format!("adb server frame truncated: {e}"))?;
    let len = parse_frame_header(&header)?;
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .map_err(|e| format!("adb server frame truncated: {e}"))?;
    Ok(payload)
}

/// Parses `Android Debug Bridge version X.Y.<proto>` from `adb --version` output.
pub fn parse_adb_protocol_version(output: &str) -> Option<u32> {
    for line in output.lines() {
        if let Some(rest) = line.trim().strip_prefix("Android Debug Bridge version ") {
            if let Some(proto) = rest.rsplit('.').next() {
                if let Ok(v) = proto.trim().parse::<u32>() {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// Parses `adb mdns services` output for a `_adb-tls-connect._tcp` `ip:port` endpoint,
/// optionally matching the IPv4/host portion of `pair_addr`.
pub fn parse_mdns_connect_endpoint(output: &str, pair_addr: Option<&str>) -> Option<String> {
    let pair_host = pair_addr
        .and_then(|addr| addr.trim().rsplit_once(':'))
        .map(|(host, _)| host);

    let mut fallback: Option<String> = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of") {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let _service = parts.next();
        let kind = parts.next()?;
        let endpoint = parts.next()?;
        if !kind.contains("_adb-tls-connect._tcp") {
            continue;
        }
        if let Some(host) = pair_host {
            if endpoint
                .rsplit_once(':')
                .is_some_and(|(ep_host, _)| ep_host == host)
            {
                return Some(endpoint.to_string());
            }
        } else if fallback.is_none() {
            fallback = Some(endpoint.to_string());
        }
        if fallback.is_none() {
            fallback = Some(endpoint.to_string());
        }
    }
    fallback
}

fn adb_client_protocol_version(path: &Path) -> Option<u32> {
    let out = Command::new(path)
        .arg("--version")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags_no_window()
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_adb_protocol_version(&stdout)
}

fn build_serial_args<'a>(serial: Option<&'a str>, args: &[&'a str]) -> Vec<&'a str> {
    let mut full_args = Vec::with_capacity(args.len() + 2);
    if let Some(serial) = serial.filter(|s| !s.is_empty()) {
        full_args.push("-s");
        full_args.push(serial);
    }
    full_args.extend_from_slice(args);
    full_args
}

/// Parses `adb devices -l`.
///
/// Lines that are not device rows (the header, blanks) are skipped rather than
/// treated as failures.
pub fn parse_devices(output: &str) -> Vec<AdbDevice> {
    let mut devices = Vec::new();

    for line in output.lines() {
        let line = line.trim_end_matches(['\r', ' ']);
        if line.is_empty() || line.starts_with("List of devices") {
            continue;
        }

        let mut fields = line.split_whitespace();
        let Some(serial) = fields.next() else {
            continue;
        };
        let Some(state) = fields.next() else {
            continue;
        };

        // `model:2201117TG` appears among the trailing fields, not at a fixed
        // position, because adb adds and removes fields between versions.
        let model = fields
            .find_map(|field| field.strip_prefix("model:"))
            .unwrap_or("")
            .to_string();

        devices.push(AdbDevice {
            serial: serial.to_string(),
            model,
            state: state.to_string(),
        });
    }

    devices
}

/// Returns true if `pm path` output indicates the package is installed.
pub fn is_pm_path_installed(output: &str) -> bool {
    output.contains("package:")
}

/// Returns true if `start-foreground-service` failed because the service is not exported
/// (hardened release APKs set `android:exported="false"` on `CameraStreamService`).
pub fn is_service_not_exported(output: &str) -> bool {
    let lower = output.to_lowercase();
    lower.contains("not exported") || lower.contains("securityexception")
}

/// Returns true if `start-foreground-service` failed because the service was not found,
/// the app is not running, or Android 12+ restricts background foreground service starts.
pub fn is_foreground_service_not_found(output: &str) -> bool {
    let lower = output.to_lowercase();
    (lower.contains("not found") && lower.contains("no service started"))
        || lower.contains("foregroundservicestartnotallowedexception")
        || lower.contains("cannot start service when app is in background")
        || lower.contains("not allowed to start service")
}

/// Returns true if `adb install` failed due to a signing key mismatch on an existing install.
pub fn is_signature_mismatch_error(output: &str) -> bool {
    let lower = output.to_lowercase();
    lower.contains("install_failed_update_incompatible")
        || lower.contains("signatures do not match")
}

/// Builds the component string to launch MainActivity for the given package.
pub fn build_activity_component(package: &str) -> String {
    format!("{package}/com.phonecam.camera.ui.MainActivity")
}

/// Builds the component string for CameraStreamService for the given package.
pub fn build_service_component(package: &str) -> String {
    format!("{package}/com.phonecam.camera.service.CameraStreamService")
}

/// Hides the console window a child process would otherwise flash.
trait NoWindow {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}

impl NoWindow for Command {
    #[cfg(windows)]
    fn creation_flags_no_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW
        self.creation_flags(0x0800_0000)
    }

    #[cfg(not(windows))]
    fn creation_flags_no_window(&mut self) -> &mut Self {
        self
    }
}

/* ------------------------------------------------------------------ */
/* Host adapter enumeration + USB runtime block (moved verbatim from */
/* `runtime.rs`, PM-7A; method names/visibility only widened to     */
/* `pub(crate)` where the remaining `runtime.rs` code needs them).    */
/* ------------------------------------------------------------------ */

/// This machine's reachable IPv4 addresses.
///
/// Virtual adapters are excluded, because they are reachable *from this machine*
/// and a phone on the Wi-Fi can only reach the address on its own subnet. With
/// four addresses advertised, a phone picked a VMware or Tailscale address about
/// three times in four and failed with "couldn't find your PC".
pub fn local_ipv4_addresses() -> Vec<String> {
    #[cfg(windows)]
    let mut addresses = windows_addresses();

    #[cfg(not(windows))]
    let mut addresses: Vec<String> = Vec::new();

    if addresses.is_empty() {
        // A loopback fallback keeps the app usable on a machine whose adapters
        // could not be enumerated, and makes the failure visible rather than
        // silent.
        addresses.push("127.0.0.1".to_string());
    }
    addresses
}

/// How long a successful adapter enumeration is reused. The beacon path asks
/// every second (`BEACON_INTERVAL_MS`); adapter changes (Wi-Fi switch, cable)
/// are picked up within this bound instead of re-running the Win32 syscall
/// on every call. Failed/empty enumerations are never cached, so a machine
/// whose adapters appear late is retried on the next call.
#[cfg(windows)]
const ADAPTER_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(windows)]
type AdapterCacheEntry = (std::time::Instant, Vec<(String, String)>);

#[cfg(windows)]
static ADAPTER_CACHE: parking_lot::Mutex<Option<AdapterCacheEntry>> = parking_lot::Mutex::new(None);

#[cfg(windows)]
fn windows_addresses() -> Vec<String> {
    windows_named_addresses()
        .into_iter()
        .map(|(_, ip)| ip)
        .collect()
}

/// (adapter description, IPv4) pairs from the same enumeration
/// `windows_addresses` uses for the beacon: behavior (blocked adapters,
/// exclusions, dedup, 30 s cache) is unchanged, but the description is kept
/// so the USB-tethering classifier can see RNDIS/NCM adapters. The beacon
/// path above simply drops the names again.
#[cfg(windows)]
fn windows_named_addresses() -> Vec<(String, String)> {
    use windows::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows::Win32::NetworkManagement::IpHelper::GET_ADAPTERS_ADDRESSES_FLAGS;
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    if let Some((at, addresses)) = ADAPTER_CACHE.lock().as_ref() {
        if at.elapsed() < ADAPTER_CACHE_TTL {
            return addresses.clone();
        }
    }

    /// Adapter descriptions that are never reachable from a phone.
    ///
    /// Matched on the description because `IfType` cannot distinguish a VMware
    /// host-only adapter from a real NIC.
    const BLOCKED: [&str; 12] = [
        "VMware",
        "VirtualBox",
        "Hyper-V",
        "Tailscale",
        "Loopback",
        "TAP-Windows",
        "OpenVPN",
        "WireGuard",
        "ZeroTier",
        "WSL",
        "Microsoft Wi-Fi Direct",
        "Bluetooth",
    ];

    let mut size: u32 = 16 * 1024;
    let mut buffer: Vec<u64> = vec![0u64; (size as usize).div_ceil(8)];
    let flags = GET_ADAPTERS_ADDRESSES_FLAGS(
        GAA_FLAG_SKIP_ANYCAST.0 | GAA_FLAG_SKIP_MULTICAST.0 | GAA_FLAG_SKIP_DNS_SERVER.0,
    );

    let mut succeeded = false;
    for _ in 0..4 {
        let mut buf_size = (buffer.len() * 8) as u32;
        // SAFETY: `buffer` is 8-byte aligned (from `Vec<u64>`) and holds `buf_size` writable bytes.
        let result = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_size,
            )
        };
        if result == 0 {
            succeeded = true;
            break;
        }
        if result == ERROR_BUFFER_OVERFLOW.0 && buf_size > (buffer.len() * 8) as u32 {
            size = buf_size;
            buffer.resize((size as usize).div_ceil(8), 0);
            continue;
        }
        return Vec::new();
    }
    if !succeeded {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut current = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;

    while !current.is_null() {
        // SAFETY: `current` traverses the valid linked list populated inside `buffer` by `GetAdaptersAddresses`.
        let adapter = unsafe { &*current };

        // SAFETY: `adapter.Description` is either null or a valid null-terminated UTF-16 string in `buffer`.
        let description = unsafe { wide_to_string(adapter.Description) };
        let blocked = BLOCKED.iter().any(|needle| description.contains(needle));

        if !blocked && adapter.OperStatus == windows::Win32::NetworkManagement::Ndis::IfOperStatusUp
        {
            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                // SAFETY: `unicast` traverses the valid unicast linked list inside `buffer`.
                let entry = unsafe { &*unicast };
                let sockaddr = entry.Address.lpSockaddr;
                if !sockaddr.is_null() {
                    // SAFETY: `sockaddr` is a non-null `SOCKADDR` header written by `GetAdaptersAddresses`.
                    let family = unsafe { (*sockaddr).sa_family };
                    if family == AF_INET {
                        // SAFETY: `sa_family == AF_INET` guarantees `sockaddr` points to a valid `SOCKADDR_IN`.
                        let sin = unsafe { &*(sockaddr as *const SOCKADDR_IN) };
                        // SAFETY: Reading `S_un_b` byte octets of an initialized `IN_ADDR`.
                        let octets = unsafe { sin.sin_addr.S_un.S_un_b };
                        let text = format!(
                            "{}.{}.{}.{}",
                            octets.s_b1, octets.s_b2, octets.s_b3, octets.s_b4
                        );

                        let excluded = text.starts_with("169.254.")
                            || text.starts_with("127.")
                            || is_cgnat(&text);
                        if !excluded && !out.iter().any(|(_, existing)| existing == &text) {
                            out.push((description.clone(), text));
                        }
                    }
                }
                unicast = entry.Next;
            }
        }

        current = adapter.Next;
    }

    if !out.is_empty() {
        *ADAPTER_CACHE.lock() = Some((std::time::Instant::now(), out.clone()));
    }
    out
}

#[cfg(not(windows))]
fn windows_named_addresses() -> Vec<(String, String)> {
    Vec::new()
}

/// The first up USB tethering (RNDIS/NCM) adapter, probed once on the
/// service port with a short timeout. Pure detection: no adb process is
/// spawned and nothing is dialed beyond the TCP probe — the phone still
/// initiates the real connection to this PC (AGENTS §1.5).
fn detect_usb_tethering_endpoint(port: u16) -> Option<UsbTetheringEndpoint> {
    let (interface_name, ip) = windows_named_addresses()
        .into_iter()
        .find(|(name, _)| crate::adb::is_usb_tethering_adapter(name))?;
    let reachable = format!("{ip}:{port}")
        .parse::<std::net::SocketAddr>()
        .map(|addr| crate::adb::probe_tcp(addr, std::time::Duration::from_millis(300)))
        .unwrap_or(false);
    Some(UsbTetheringEndpoint {
        interface_name,
        ip,
        reachable,
    })
}

/// `100.64.0.0/10`, which Tailscale uses.
#[cfg(windows)]
pub(crate) fn is_cgnat(address: &str) -> bool {
    let mut parts = address.split('.');
    if parts.next() != Some("100") {
        return false;
    }
    match parts.next().and_then(|s| s.parse::<u32>().ok()) {
        Some(second) => (64..=127).contains(&second),
        None => false,
    }
}

/// Converts a null-terminated Win32 `PWSTR` into a `String`.
///
/// # Safety
/// `ptr` must either be null or point to a valid, null-terminated UTF-16 string
/// that remains immutable for the duration of the call.
#[cfg(windows)]
unsafe fn wide_to_string(ptr: windows::core::PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    // SAFETY: Caller guarantees `ptr` points to a null-terminated UTF-16 buffer.
    while unsafe { *ptr.0.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `ptr.0` has at least `len` initialized `u16` elements before the terminator.
    let slice = unsafe { std::slice::from_raw_parts(ptr.0, len) };
    String::from_utf16_lossy(slice)
}

impl Runtime {
    pub(crate) fn service_port(&self) -> u16 {
        let p = self.port.load(Ordering::Relaxed);
        if p > 0 && p <= u16::MAX as i64 {
            p as u16
        } else {
            SERVICE_PORT
        }
    }

    /// Starts the persistent ADB `track-devices` reader, once.
    ///
    /// A scoped current-thread tokio runtime on its own thread owns one
    /// TCP connection to the local ADB server (see
    /// [`crate::adb::TrackDevicesHandle`]): the server pushes the device
    /// list on every change, so steady-state USB detection involves no
    /// `adb.exe` spawns and no 2s polling latency. Each push is applied
    /// through `poll_usb`, the same path the subprocess poll used, so
    /// `usb.available` (a phone is listed) and `usb.adbAvailable` (the
    /// tools were located) keep their existing meanings —
    /// `sync_usb_state` derives the second from the located handle, never
    /// from the pushed list. Until the first push ever arrives,
    /// `poll_usb` still falls back to the subprocess once per episode.
    fn spawn_track_devices(&self) {
        if self
            .track_devices_started
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        if self.self_weak.upgrade().is_none() {
            self.track_devices_started.store(false, Ordering::Relaxed);
            return;
        }
        // The callback captures only the weak self-handle: holding a strong
        // `Arc<Runtime>` in the task would cycle through
        // `track_devices_handle` and keep this `Runtime` alive forever.
        let weak = self.self_weak.clone();
        let on_devices = move |devices: Vec<crate::adb::AdbDevice>| {
            let Some(runtime) = weak.upgrade() else {
                return;
            };
            // The guard drops at the end of this statement, before
            // `poll_usb` — no lock is held across it or any `.await`.
            *runtime.tracked_devices.lock() = Some(devices);
            runtime.poll_usb();
        };
        match crate::adb::TrackDevicesHandle::spawn(on_devices) {
            Ok(handle) => {
                *self.track_devices_handle.lock() = Some(handle);
            }
            Err(error) => {
                tracing::warn!(
                    "could not start adb track-devices runtime ({error}); subprocess fallback until it connects"
                );
                self.track_devices_started.store(false, Ordering::Relaxed);
            }
        }
    }

    /// Stops the track-devices task, if spawned, joining its thread.
    ///
    /// Called on deliberate quit; dropping this `Runtime` does the same
    /// through the handle's `Drop`. Hiding the window to the tray does
    /// not call this: the task keeps its lifetime with the app.
    pub fn stop_track_devices(&self) {
        let handle = {
            let mut slot = self.track_devices_handle.lock();
            slot.take()
        };
        // Dropped outside the lock: `Drop` signals shutdown and joins.
        drop(handle);
        self.track_devices_started.store(false, Ordering::Relaxed);
    }

    /// Locates adb, once, and remembers why it failed if it did.
    ///
    /// Called at startup and again by `refresh_usb`, because a developer build can
    /// gain the platform tools while the app is open, and a copy can be removed
    /// or quarantined after installation.
    pub fn refresh_usb(&self) {
        self.adb_checked.store(true, Ordering::Relaxed);
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()));

        match crate::adb::Adb::locate(exe_dir.as_deref()) {
            Ok(adb) => {
                tracing::info!("adb found at {}", adb.path().display());
                *self.adb.lock() = Some(adb);
                *self.adb_error.lock() = None;
                self.spawn_track_devices();
                self.poll_usb();
            }
            Err(error) => {
                tracing::warn!("{error}");
                *self.adb.lock() = None;
                *self.adb_error.lock() = Some(error);
                *self.tracked_devices.lock() = None;
                self.sync_usb_state(Vec::new(), false);
            }
        }
    }

    /// Reads the cable state and publishes it.
    ///
    /// Steady state is push-based: the track-devices task owns the ADB
    /// server connection and applies every list change by calling this
    /// method with the pushed list already cached. The `adb devices`
    /// subprocess below is only the fallback for while that connection has
    /// never been established (server unreachable at connect), and the
    /// fallback is logged once per episode.
    pub fn poll_usb(&self) {
        let adb = self.adb.lock().clone();
        let tracked = if adb.is_some() {
            self.tracked_devices.lock().clone()
        } else {
            None
        };
        let devices = match tracked {
            Some(devices) => {
                self.track_fallback_logged.store(false, Ordering::Relaxed);
                *self.adb_error.lock() = None;
                devices
            }
            None => {
                if adb.is_some()
                    && self
                        .track_fallback_logged
                        .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
                        .is_ok()
                {
                    tracing::warn!(
                        "adb track-devices unavailable; falling back to subprocess `adb devices -l` polling"
                    );
                    self.log_info(
                        "USB device tracking fallback: polling `adb devices` (ADB server not reachable for track-devices)",
                    );
                }
                match adb.as_ref() {
                    Some(adb) => match adb.devices() {
                        Ok(devices) => {
                            *self.adb_error.lock() = None;
                            devices
                        }
                        Err(error) => {
                            *self.adb_error.lock() = Some(error);
                            Vec::new()
                        }
                    },
                    None => Vec::new(),
                }
            }
        };

        let target_serial = {
            let mut active = self.active_usb_serial.lock();
            if let Some(selected) = active.as_ref() {
                if !devices
                    .iter()
                    .any(|d| &d.serial == selected && d.is_ready())
                {
                    *active = None;
                }
            }
            active.clone().or_else(|| {
                devices
                    .iter()
                    .find(|d| {
                        d.is_ready() && !phonecam_ui::views::is_wireless_adb_serial(&d.serial)
                    })
                    .or_else(|| devices.iter().find(|d| d.is_ready()))
                    .map(|d| d.serial.clone())
            })
        };

        let port = self.service_port();
        // Reuse the last `reverse --list` answer while the device list and
        // target serial are unchanged; connect/disconnect invalidate it.
        // Without this, every 2s poll spawns another adb subprocess just to
        // re-ask a question whose inputs did not move.
        let forwarding = target_serial.as_deref().is_some_and(|serial| {
            let cached = {
                let cache = self.forwarding_cache.lock();
                cache
                    .as_ref()
                    .filter(|(cached_serial, cached_devices, _)| {
                        cached_serial == serial && *cached_devices == devices
                    })
                    .map(|(_, _, value)| *value)
            };
            cached.unwrap_or_else(|| {
                let value = adb
                    .as_ref()
                    .map(|adb| adb.is_reverse_active(port, Some(serial)))
                    .unwrap_or(false);
                *self.forwarding_cache.lock() = Some((serial.to_string(), devices.clone(), value));
                value
            })
        });

        let auto_usb_serial = devices
            .iter()
            .find(|d| d.is_ready() && !phonecam_ui::views::is_wireless_adb_serial(&d.serial))
            .map(|d| d.serial.clone());

        {
            let mut last = self.last_auto_usb_serial.lock();
            if let Some(prev) = last.as_ref() {
                if !devices.iter().any(|d| &d.serial == prev && d.is_ready()) {
                    *last = None;
                }
            }
        }

        self.sync_usb_state(devices, forwarding);

        let auto_connect = self.state.lock().settings.auto_connect_usb;
        let is_idle_and_unpaired = self.session.device_id.lock().is_empty()
            && *self.session.phase.lock() == StreamPhase::Idle;
        if auto_connect && self.running.load(Ordering::Relaxed) && is_idle_and_unpaired {
            if let Some(serial) = auto_usb_serial {
                let already_tried = self.last_auto_usb_serial.lock().as_deref() == Some(&serial);
                if !already_tried
                    && self
                        .usb_connecting
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
                        .is_ok()
                {
                    *self.last_auto_usb_serial.lock() = Some(serial.clone());
                    if let Some(rt) = self.self_weak.upgrade() {
                        let spawned = std::thread::Builder::new()
                            .name("phonecam-usb-autoconnect".to_string())
                            .spawn(move || {
                                rt.connect_usb_device(Some(serial));
                                rt.usb_connecting.store(false, Ordering::SeqCst);
                            });
                        if spawned.is_err() {
                            self.usb_connecting.store(false, Ordering::SeqCst);
                        }
                    } else {
                        self.usb_connecting.store(false, Ordering::SeqCst);
                    }
                }
            }
        }
    }

    pub(crate) fn sync_usb_state(&self, devices: Vec<crate::adb::AdbDevice>, forwarding: bool) {
        // `adb_available` is a claim that adb was **found and can be run**. Before
        // the first locate attempt nothing is known, and reporting `false` there
        // made the UI say "Cable tools missing" on a machine that had never been
        // checked. The error is the evidence: no handle and no error means "not
        // checked yet".
        let adb_available = self.adb.lock().is_some();
        let authorized = devices.iter().any(|d| d.is_ready());
        let has_unauthorized = devices.iter().any(|d| d.state == "unauthorized");
        let has_offline = devices.iter().any(|d| d.state == "offline");
        let error = self.adb_error.lock().clone();
        let active_forwarding_serial = if forwarding {
            self.active_usb_serial.lock().clone()
        } else {
            None
        };

        let usb_status = phonecam_protocol::UsbStatus {
            adb_available,
            available: !devices.is_empty(),
            authorized,
            devices: devices
                .iter()
                .map(|d| phonecam_protocol::AdbDevice {
                    serial: d.serial.clone(),
                    model: d.model.clone(),
                    state: d.state.clone(),
                })
                .collect(),
            forwarding,
            error: error.clone(),
        };

        *self.usb_status.lock() = usb_status.clone();

        {
            let mut state = self.state.lock();
            state.active_forwarding_serial = active_forwarding_serial;
            if let Some(core) = &mut state.core {
                core.usb = usb_status;
            }

            // Emit UsbUnauthorized ONLY when an unauthorized device is present, and
            // AdbOffline when offline devices are present without any ready device.
            let notice = if has_unauthorized && !authorized {
                Some((FailureCode::UsbUnauthorized, "usb"))
            } else if has_offline && !authorized {
                Some((FailureCode::AdbOffline, "usb"))
            } else if self.adb_checked.load(Ordering::Relaxed) && error.is_some() && !adb_available
            {
                // Only a recorded failure counts. Absence of evidence is not
                // evidence that the install is broken.
                Some((FailureCode::UsbMissing, "usb"))
            } else {
                None
            };

            match notice {
                Some((code, key)) => {
                    let message = error.unwrap_or_default();
                    state.add_notice(code, vec![("message".into(), message)], key.to_string());
                }
                None => state.dismiss_notice("usb"),
            }
        }
        self.sync_usb_tethering_state();
        self.bump_state_version();
    }

    /// Re-detects the USB tethering endpoint and publishes it to
    /// `state.usb_tethering`. Called from `sync_usb_state` (the existing USB
    /// publish point on the `poll_usb` path), so it also runs when adb was
    /// never located — the zero-ADB case it exists for. It only reads the
    /// cached adapter enumeration and probes the service port; it spawns no
    /// adb process and changes neither `usb.available` nor `adb_available`.
    /// There is no desktop connect-by-address to attempt here: the phone
    /// dials this PC (§1.5), and the only desktop socket those effects own is
    /// the adb reverse tunnel (`connect_usb_device`), so detection stays
    /// status-only and the UI button drives the existing pairing/manual
    /// phone-side connect instead.
    fn sync_usb_tethering_state(&self) {
        let endpoint = detect_usb_tethering_endpoint(self.service_port());
        self.state.lock().usb_tethering = endpoint;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_device_list_parses() {
        let output = "List of devices attached\r\n\
                      1234567890   device product:lineage model:2201117TG device:camellia transport_id:1\r\n";
        let devices = parse_devices(output);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].serial, "1234567890");
        assert_eq!(devices[0].model, "2201117TG");
        assert_eq!(devices[0].state, "device");
        assert!(devices[0].is_ready());
    }

    #[test]
    fn an_empty_list_is_empty_not_an_error() {
        assert!(parse_devices("List of devices attached\r\n\r\n").is_empty());
        assert!(parse_devices("").is_empty());
    }

    #[test]
    fn an_unauthorized_device_is_listed_but_not_ready() {
        let output = "List of devices attached\n\
                      abc123\tunauthorized\n";
        let devices = parse_devices(output);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].state, "unauthorized");
        assert!(
            !devices[0].is_ready(),
            "an unauthorized phone must not be treated as usable"
        );
    }

    #[test]
    fn several_phones_are_all_listed() {
        let output = "List of devices attached\n\
                      a1\tdevice model:Pixel\n\
                      b2\tdevice model:Redmi\n";
        let devices = parse_devices(output);
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[1].model, "Redmi");
    }

    #[test]
    fn a_device_without_a_model_still_parses() {
        let output = "List of devices attached\n1234\tdevice\n";
        let devices = parse_devices(output);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].model, "");
    }

    #[test]
    fn an_offline_device_is_not_ready() {
        let output = "List of devices attached\n1234\toffline\n";
        let devices = parse_devices(output);
        assert!(!devices[0].is_ready());
    }

    #[test]
    fn a_missing_adb_names_the_fix() {
        let error = Adb::locate(Some(std::path::Path::new(r"Z:\definitely\not\here")));
        // PATH may still resolve a real adb on a developer machine, so only the
        // failure wording is pinned.
        if let Err(message) = error {
            assert!(message.contains("platform-tools"), "message was {message}");
            assert!(message.contains("wasn't found"), "message was {message}");
        }
    }

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "phonecam_adb_test_{prefix}_{}_{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn locate_finds_dist_unpacked_from_target_release_and_workspace() {
        let _guard = ENV_LOCK.lock().unwrap();
        let root = TempDirGuard::new("dist_unpacked");
        let dist_adb = root.0.join("dist").join("unpacked").join(ADB_EXE);
        std::fs::create_dir_all(dist_adb.parent().unwrap()).unwrap();
        std::fs::write(&dist_adb, b"").unwrap();

        let target_release = root.0.join("target").join("release");
        std::fs::create_dir_all(&target_release).unwrap();
        let found_from_release =
            Adb::locate(Some(&target_release)).expect("locate from target/release");
        assert_eq!(
            found_from_release.path().canonicalize().unwrap(),
            dist_adb.canonicalize().unwrap()
        );

        let bin_dir = root.0.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let found_from_bin = Adb::locate(Some(&bin_dir)).expect("locate from exe_dir/..");
        assert_eq!(
            found_from_bin.path().canonicalize().unwrap(),
            dist_adb.canonicalize().unwrap()
        );

        // CWD lookup is disabled by default (anti-hijack). It must NOT resolve to
        // an arbitrary `cwd/dist/unpacked/adb.exe` unless PHONECAM_ALLOW_CWD_ADB=1.
        if let Ok(found_from_workspace) = Adb::locate_in(None, Some(&root.0)) {
            assert_ne!(
                found_from_workspace.path().canonicalize().unwrap(),
                dist_adb.canonicalize().unwrap(),
                "CWD adb.exe must not be preferred without PHONECAM_ALLOW_CWD_ADB=1"
            );
        }

        // exe_dir itself stays highest priority over dist/unpacked.
        let exe_adb = target_release.join(ADB_EXE);
        std::fs::write(&exe_adb, b"").unwrap();
        let found_beside_exe = Adb::locate(Some(&target_release)).expect("locate beside exe");
        assert_eq!(
            found_beside_exe.path().canonicalize().unwrap(),
            exe_adb.canonicalize().unwrap()
        );
    }

    #[test]
    fn locate_respects_phonecam_adb_path_override() {
        let _guard = ENV_LOCK.lock().unwrap();
        let root = TempDirGuard::new("adb_env_override");
        let custom_adb = root.0.join("custom-adb.exe");
        std::fs::write(&custom_adb, b"").unwrap();

        std::env::set_var("PHONECAM_ADB_PATH", &custom_adb);
        let found =
            Adb::locate(None).expect("locate should find custom adb from PHONECAM_ADB_PATH");
        std::env::remove_var("PHONECAM_ADB_PATH");

        assert_eq!(
            found.path().canonicalize().unwrap(),
            custom_adb.canonicalize().unwrap()
        );
    }

    #[test]
    fn serial_args_prefix_dash_s_when_present() {
        assert_eq!(
            build_serial_args(None, &["reverse", "--list"]),
            vec!["reverse", "--list"]
        );
        assert_eq!(
            build_serial_args(Some(""), &["reverse", "--list"]),
            vec!["reverse", "--list"]
        );
        assert_eq!(
            build_serial_args(Some("XYZ123"), &["reverse", "tcp:48721", "tcp:48721"]),
            vec!["-s", "XYZ123", "reverse", "tcp:48721", "tcp:48721"]
        );
    }

    #[test]
    fn pm_path_installed_detection() {
        assert!(is_pm_path_installed(
            "package:/data/app/~~a/com.phonecam.camera-b/base.apk\r\n"
        ));
        assert!(is_pm_path_installed(
            "package:/system/priv-app/com.phonecam.camera.debug/base.apk"
        ));
        assert!(!is_pm_path_installed(""));
        assert!(!is_pm_path_installed(
            "Error: package com.phonecam.camera not found\n"
        ));
    }

    #[test]
    fn foreground_service_not_found_detection() {
        assert!(is_foreground_service_not_found(
            "Error: Not found; no service started"
        ));
        assert!(is_foreground_service_not_found(
            "Error: Not found; no service started."
        ));
        assert!(is_foreground_service_not_found(
            "Error: not found; no service started\r\n"
        ));
        assert!(is_foreground_service_not_found(
            "android.app.ForegroundServiceStartNotAllowedException: Service.startForeground() not allowed"
        ));
        assert!(is_foreground_service_not_found(
            "Error: cannot start service when app is in background"
        ));
        assert!(is_foreground_service_not_found(
            "app is not allowed to start service in background"
        ));
        assert!(!is_foreground_service_not_found(
            "Starting service: Intent { cmp=com.phonecam.camera/.service.CameraStreamService }\n"
        ));
        assert!(!is_foreground_service_not_found(
            "java.lang.SecurityException: Permission Denial"
        ));
    }

    #[test]
    fn component_builders_match_android_manifest() {
        assert_eq!(
            build_activity_component("com.phonecam.camera"),
            "com.phonecam.camera/com.phonecam.camera.ui.MainActivity"
        );
        assert_eq!(
            build_activity_component("com.phonecam.camera.debug"),
            "com.phonecam.camera.debug/com.phonecam.camera.ui.MainActivity"
        );
        assert_eq!(
            build_service_component("com.phonecam.camera"),
            "com.phonecam.camera/com.phonecam.camera.service.CameraStreamService"
        );
        assert_eq!(
            build_service_component("com.phonecam.camera.debug"),
            "com.phonecam.camera.debug/com.phonecam.camera.service.CameraStreamService"
        );
    }

    #[test]
    fn signature_mismatch_error_detection() {
        assert!(is_signature_mismatch_error(
            "adb: failed to install PhoneCam.apk: Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: Existing package com.phonecam.camera signatures do not match newer version; ignoring!]"
        ));
        assert!(is_signature_mismatch_error(
            "Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE]"
        ));
        assert!(is_signature_mismatch_error(
            "Package com.phonecam.camera signatures do not match previously installed version"
        ));
        assert!(!is_signature_mismatch_error(
            "Failure [INSTALL_FAILED_INSUFFICIENT_STORAGE]"
        ));
        assert!(!is_signature_mismatch_error("Success\n"));
    }

    #[test]
    fn service_not_exported_detection() {
        assert!(is_service_not_exported(
            "Starting service: Intent { cmp=com.phonecam.camera/.service.CameraStreamService }\nError: Requires permission not exported from uid 10419"
        ));
        assert!(is_service_not_exported(
            "java.lang.SecurityException: Permission Denial: startForegroundService"
        ));
        assert!(!is_service_not_exported(
            "Starting service: Intent { cmp=com.phonecam.camera/.service.CameraStreamService }\n"
        ));
    }

    #[test]
    fn wireless_adb_arg_validation_rejects_empty_whitespace_and_flags() {
        let adb = Adb {
            path: PathBuf::from("adb"),
        };
        assert!(adb.pair("", "123456").is_err());
        assert!(adb.pair("192.168.1.50:37123", "").is_err());
        assert!(adb.pair("-s", "123456").is_err());
        assert!(adb.pair("192.168.1.50:37123 extra", "123456").is_err());
        assert!(adb.connect("").is_err());
        assert!(adb.connect("--help").is_err());
        assert!(adb.connect("192.168.1.50:5555\n").is_err());
        assert!(adb.disconnect(" ").is_err());
        assert!(adb.disconnect("-H").is_err());
        assert_eq!(
            validate_adb_arg("  192.168.1.50:5555  ", "device address").unwrap(),
            "192.168.1.50:5555"
        );
    }

    #[test]
    fn service_frame_is_length_prefixed_hex() {
        let mut buf: Vec<u8> = Vec::new();
        write_service_frame(&mut buf, "host:track-devices").unwrap();
        assert_eq!(buf, b"0012host:track-devices");
        let mut buf: Vec<u8> = Vec::new();
        write_service_frame(&mut buf, "host:track-devices-l").unwrap();
        assert_eq!(buf, b"0014host:track-devices-l");
    }

    #[test]
    fn read_frame_parses_track_devices_payloads() {
        // Plain track-devices push: `serial<TAB>state` lines, no header.
        let mut data: &[u8] = b"000eserial\tdevice\n";
        let payload = read_frame(&mut data).unwrap();
        let devices = parse_devices(&String::from_utf8_lossy(&payload));
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].serial, "serial");
        assert_eq!(devices[0].state, "device");
        assert_eq!(devices[0].model, "");

        // The `-l` push carries the same extra fields as `devices -l`.
        let mut data: &[u8] = b"0017abc device model:Pixel\n";
        let payload = read_frame(&mut data).unwrap();
        let devices = parse_devices(&String::from_utf8_lossy(&payload));
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].model, "Pixel");

        // An empty push is an empty list, not an error.
        let mut data: &[u8] = b"0000";
        assert!(read_frame(&mut data).unwrap().is_empty());

        // Garbage headers and oversized frames are errors, not panics.
        let mut data: &[u8] = b"zzzz";
        assert!(read_frame(&mut data).is_err());
        let mut data: &[u8] = b"fffff";
        assert!(read_frame(&mut data).is_err());
    }

    #[test]
    fn parse_adb_protocol_version_and_mdns_connect_endpoint() {
        let ver = "Android Debug Bridge version 1.0.41\nVersion 35.0.2-12147458\n";
        assert_eq!(parse_adb_protocol_version(ver), Some(41));
        assert_eq!(parse_adb_protocol_version("not adb output"), None);

        let mdns = "\
List of discovered mdns services
adb-phone-123\t_adb-tls-pairing._tcp\t192.168.1.50:37123
adb-phone-123\t_adb-tls-connect._tcp\t192.168.1.50:41451
adb-other-456\t_adb-tls-connect._tcp\t192.168.1.99:42222
";
        assert_eq!(
            parse_mdns_connect_endpoint(mdns, Some("192.168.1.50:37123")).as_deref(),
            Some("192.168.1.50:41451")
        );
        assert_eq!(
            parse_mdns_connect_endpoint(mdns, Some("192.168.1.99:39000")).as_deref(),
            Some("192.168.1.99:42222")
        );
    }

    // --- Scoped tokio track-devices against a fake local ADB server. ---
    //
    // No `#[tokio::test]`: the `macros` feature stays disabled, so each test
    // builds a current-thread runtime by hand, exactly as production does.

    fn track_test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime")
    }

    async fn fake_write_frame(stream: &mut tokio::net::TcpStream, payload: &[u8]) {
        write_all_async(stream, format!("{:04x}", payload.len()).as_bytes())
            .await
            .unwrap();
        write_all_async(stream, payload).await.unwrap();
    }

    async fn fake_read_service(stream: &mut tokio::net::TcpStream) -> String {
        let mut header = [0u8; 4];
        read_exact_async(stream, &mut header).await.unwrap();
        let len = parse_frame_header(&header).unwrap();
        let mut payload = vec![0u8; len];
        read_exact_async(stream, &mut payload).await.unwrap();
        String::from_utf8(payload).unwrap()
    }

    /// Holds the connection open until the client goes away (shutdown).
    async fn fake_hold_until_client_leaves(stream: &mut tokio::net::TcpStream) {
        let mut byte = [0u8; 1];
        let _ = read_exact_async(stream, &mut byte).await;
    }

    #[test]
    fn tokio_track_devices_falls_back_to_plain_and_pushes_then_shuts_down() {
        track_test_runtime().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                // `host:track-devices-l` is rejected with FAIL + a framed reason…
                let (mut rejected, _) = listener.accept().await.unwrap();
                assert_eq!(
                    fake_read_service(&mut rejected).await,
                    "host:track-devices-l"
                );
                write_all_async(&mut rejected, b"FAIL").await.unwrap();
                fake_write_frame(&mut rejected, b"unknown service").await;
                drop(rejected);

                // …so the client retries with the plain service on a fresh
                // connection, gets OKAY, and receives a pushed list.
                let (mut stream, _) = listener.accept().await.unwrap();
                assert_eq!(fake_read_service(&mut stream).await, "host:track-devices");
                write_all_async(&mut stream, b"OKAY").await.unwrap();
                fake_write_frame(&mut stream, b"serial\tdevice model:Pixel\n").await;
                fake_hold_until_client_leaves(&mut stream).await;
            });

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut handle =
                TrackDevicesHandle::spawn_at(addr, Duration::from_millis(50), move |devices| {
                    let _ = tx.send(devices);
                })
                .unwrap();

            let pushed = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("timed out waiting for the pushed device list")
                .expect("push channel closed");
            assert_eq!(pushed.len(), 1);
            assert_eq!(pushed[0].serial, "serial");
            assert_eq!(pushed[0].state, "device");
            assert_eq!(pushed[0].model, "Pixel");

            handle.shutdown();
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .expect("fake server did not finish after client shutdown")
                .unwrap();
        });
    }

    #[test]
    fn tokio_track_devices_reconnects_after_the_server_drops_the_connection() {
        track_test_runtime().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut first, _) = listener.accept().await.unwrap();
                assert_eq!(fake_read_service(&mut first).await, "host:track-devices-l");
                write_all_async(&mut first, b"OKAY").await.unwrap();
                fake_write_frame(&mut first, b"one\tdevice\n").await;
                drop(first);

                // The client reconnects on its own and gets the new list.
                let (mut second, _) = listener.accept().await.unwrap();
                assert_eq!(fake_read_service(&mut second).await, "host:track-devices-l");
                write_all_async(&mut second, b"OKAY").await.unwrap();
                fake_write_frame(&mut second, b"two\tdevice\n").await;
                fake_hold_until_client_leaves(&mut second).await;
            });

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut handle =
                TrackDevicesHandle::spawn_at(addr, Duration::from_millis(50), move |devices| {
                    let _ = tx.send(devices);
                })
                .unwrap();

            for expected_serial in ["one", "two"] {
                let pushed = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                    .await
                    .expect("timed out waiting for a reconnected push")
                    .expect("push channel closed");
                assert_eq!(pushed.len(), 1);
                assert_eq!(pushed[0].serial, expected_serial);
            }

            handle.shutdown();
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .expect("fake server did not finish after client shutdown")
                .unwrap();
        });
    }

    #[test]
    fn tokio_track_devices_retries_until_the_server_appears() {
        track_test_runtime().block_on(async {
            // Reserve an address, then close it: connects are refused until
            // the fake server binds the same port below.
            let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = probe.local_addr().unwrap();
            drop(probe);

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut handle =
                TrackDevicesHandle::spawn_at(addr, Duration::from_millis(50), move |devices| {
                    let _ = tx.send(devices);
                })
                .unwrap();

            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(
                rx.try_recv().is_err(),
                "no push may arrive before the server exists"
            );

            let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                assert_eq!(fake_read_service(&mut stream).await, "host:track-devices-l");
                write_all_async(&mut stream, b"OKAY").await.unwrap();
                fake_write_frame(&mut stream, b"late\tdevice\n").await;
                fake_hold_until_client_leaves(&mut stream).await;
            });

            let pushed = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("timed out waiting for the push after the server appeared")
                .expect("push channel closed");
            assert_eq!(pushed.len(), 1);
            assert_eq!(pushed[0].serial, "late");

            handle.shutdown();
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .expect("fake server did not finish after client shutdown")
                .unwrap();
        });
    }

    #[test]
    fn usb_tethering_classifier_accepts_real_rndis_ncm_descriptions() {
        for name in [
            "Remote NDIS based Internet Sharing Device",
            "Remote NDIS based Internet Sharing Device #2",
            "USB-Ethernet/RNDIS Gadget",
            "USB Ethernet/RNDIS Gadget",
            "RNDIS Gadget",
            "CDC NCM Device",
            "USB NCM Network Adapter",
            "CDC-ECM Gadget",
        ] {
            assert!(
                is_usb_tethering_adapter(name),
                "{name:?} is a tethering adapter description"
            );
        }
        // Case-insensitive: Windows/driver casing varies by OEM.
        assert!(is_usb_tethering_adapter(
            "remote ndis based internet sharing device"
        ));
        assert!(is_usb_tethering_adapter("usb-ethernet/rndis gadget"));
    }

    #[test]
    fn usb_tethering_classifier_rejects_wifi_physical_ethernet_and_vpn() {
        for name in [
            "Intel(R) Wi-Fi 6 AX201",
            "Realtek PCIe GbE Family Controller",
            "Intel(R) Ethernet Connection (2) I219-V",
            "VMware Virtual Ethernet Adapter for VMnet1",
            "Hyper-V Virtual Ethernet Adapter",
            "TAP-Windows Adapter V9",
            "WireGuard Tunnel",
            "OpenVPN Data Channel Offload",
            "Bluetooth Device (Personal Area Network)",
            "",
        ] {
            assert!(
                !is_usb_tethering_adapter(name),
                "{name:?} is not a USB tethering adapter"
            );
        }
    }

    #[test]
    fn probe_tcp_distinguishes_a_listening_port_from_a_closed_one() {
        // Listening: a local listener on an ephemeral port accepts the probe.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let listening = listener.local_addr().unwrap();
        assert!(probe_tcp(listening, Duration::from_secs(2)));
        drop(listener);

        // Closed: bind then drop, so the port is free and refuses connects.
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = probe.local_addr().unwrap();
        drop(probe);
        assert!(!probe_tcp(closed, Duration::from_millis(500)));
    }
}
