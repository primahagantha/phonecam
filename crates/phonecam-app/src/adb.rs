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
use std::time::Duration;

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

        if let Some(cwd) = current_dir {
            bundled_candidates.push(cwd.join(ADB_EXE));
            bundled_candidates.push(cwd.join("dist").join("unpacked").join(ADB_EXE));
            bundled_candidates.push(cwd.join("platform-tools").join(ADB_EXE));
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

/// One persistent `host:track-devices` connection to the local ADB server.
///
/// The server answers `OKAY`, then pushes the device list as repeated
/// 4-hex-length-framed payloads — once immediately, then on every change —
/// so one connection replaces a subprocess `adb devices` spawn per poll.
/// The `-l` variant is tried first because its payload carries the same
/// `model:` field [`parse_devices`] reads from `devices -l`; a server that
/// rejects it with `FAIL` gets a fresh connection with the plain service.
pub struct TrackDevices {
    stream: std::net::TcpStream,
}

impl TrackDevices {
    /// Connects to the ADB server on `127.0.0.1:<ANDROID_ADB_SERVER_PORT|5037>`
    /// and subscribes to device-list pushes.
    pub fn connect() -> Result<Self, String> {
        match Self::connect_service("host:track-devices-l") {
            Ok(stream) => Ok(Self { stream }),
            Err(long_error) => match Self::connect_service("host:track-devices") {
                Ok(stream) => Ok(Self { stream }),
                Err(plain_error) => Err(format!("{long_error}; {plain_error}")),
            },
        }
    }

    fn connect_service(service: &str) -> Result<std::net::TcpStream, String> {
        use std::io::Read;
        use std::net::{SocketAddr, TcpStream};

        let addr = SocketAddr::from(([127, 0, 0, 1], adb_server_port()));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(1_000))
            .map_err(|e| format!("adb server at {addr} unreachable: {e}"))?;
        let _ = stream.set_nodelay(true);
        write_service_frame(&mut stream, service)?;
        let mut status = [0u8; 4];
        stream
            .read_exact(&mut status)
            .map_err(|e| format!("adb server closed during {service}: {e}"))?;
        if status != *b"OKAY" {
            // `FAIL` is followed by one framed reason, then the server closes.
            let reason = read_frame(&mut stream).unwrap_or_default();
            return Err(format!(
                "adb server rejected {service}: {}",
                String::from_utf8_lossy(&reason).trim()
            ));
        }
        Ok(stream)
    }

    /// Blocks until the server pushes the next device list.
    pub fn next_update(&mut self) -> Result<Vec<AdbDevice>, String> {
        let payload = read_frame(&mut self.stream)?;
        Ok(parse_devices(&String::from_utf8_lossy(&payload)))
    }
}

/// Writes one ADB host-service request: 4-hex length prefix plus service name.
fn write_service_frame<W: std::io::Write>(writer: &mut W, service: &str) -> Result<(), String> {
    writer
        .write_all(format!("{:04x}{service}", service.len()).as_bytes())
        .map_err(|e| format!("could not write to adb server: {e}"))
}

/// Reads one ADB framed payload (4-hex length plus that many bytes).
fn read_frame<R: std::io::Read>(reader: &mut R) -> Result<Vec<u8>, String> {
    let mut header = [0u8; 4];
    reader
        .read_exact(&mut header)
        .map_err(|e| format!("adb server frame truncated: {e}"))?;
    let header = std::str::from_utf8(&header)
        .map_err(|_| "adb server frame header is not text".to_string())?;
    let len = usize::from_str_radix(header, 16)
        .map_err(|_| format!("adb server frame header is not hex: {header}"))?;
    if len > 1_000_000 {
        return Err(format!("adb server frame too large: {len}"));
    }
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

        let found_from_workspace =
            Adb::locate_in(None, Some(&root.0)).expect("locate from workspace current_dir");
        assert_eq!(
            found_from_workspace.path().canonicalize().unwrap(),
            dist_adb.canonicalize().unwrap()
        );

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
}
