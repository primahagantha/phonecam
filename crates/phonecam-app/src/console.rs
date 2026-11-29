//! On-demand Win32 debug console management.
//!
//! PhoneCam launches on Windows with `windows_subsystem = "windows"` so normal
//! desktop sessions never flash an unwanted `CMD` window. When `--console` is
//! passed on the CLI or the user toggles "Show debug console (CMD)" in
//! Preferences, this module attaches to a parent console or allocates a hidden-`[X]`
//! debug console and receives formatted `tracing` lines directly via Win32
//! `WriteFile` (bypassing Rust CRT `fd 2` caching).

use std::sync::atomic::{AtomicBool, Ordering};

static CONSOLE_ALLOCATED: AtomicBool = AtomicBool::new(false);
static CONSOLE_VISIBLE: AtomicBool = AtomicBool::new(false);

/// Returns whether the debug console is currently visible and should receive log lines.
pub fn is_visible() -> bool {
    CONSOLE_VISIBLE.load(Ordering::Acquire)
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{CONSOLE_ALLOCATED, CONSOLE_VISIBLE};
    use parking_lot::Mutex;
    use std::sync::atomic::Ordering;
    use windows::core::w;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Console::{
        AllocConsole, AttachConsole, GetConsoleWindow, GetStdHandle, SetConsoleTitleW,
        ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DeleteMenu, GetSystemMenu, ShowWindow, MF_BYCOMMAND, SC_CLOSE, SW_HIDE, SW_SHOW,
    };

    static CONSOLE_WRITE_LOCK: Mutex<()> = Mutex::new(());

    fn has_console_window() -> Option<HWND> {
        // SAFETY: `GetConsoleWindow` takes no arguments and returns either a valid
        // console window handle or a null HWND when no console is attached.
        let hwnd = unsafe { GetConsoleWindow() };
        if hwnd.0.is_null() {
            None
        } else {
            Some(hwnd)
        }
    }

    fn disable_close_button(hwnd: HWND) {
        // SAFETY: `hwnd` is a non-null HWND returned by `GetConsoleWindow`.
        // `GetSystemMenu(hwnd, false)` returns either null or the window's system
        // menu handle, and `DeleteMenu` with `MF_BYCOMMAND` safely removes `SC_CLOSE`
        // if present so closing the debug console cannot terminate `phonecam.exe`.
        unsafe {
            let hmenu = GetSystemMenu(hwnd, false);
            if !hmenu.0.is_null() {
                let _ = DeleteMenu(hmenu, SC_CLOSE, MF_BYCOMMAND);
            }
        }
    }

    pub fn set_visible(visible: bool, try_attach_parent: bool) {
        if visible {
            if !CONSOLE_ALLOCATED.load(Ordering::Acquire) {
                let mut allocated_new = false;
                if has_console_window().is_none() {
                    let attached = if try_attach_parent {
                        // SAFETY: `AttachConsole(ATTACH_PARENT_PROCESS)` is a standard
                        // Win32 call that attaches to the parent process's console if
                        // one exists and returns an error otherwise without UB.
                        unsafe { AttachConsole(ATTACH_PARENT_PROCESS).is_ok() }
                    } else {
                        false
                    };
                    if !attached {
                        // SAFETY: `AllocConsole` allocates a fresh Win32 console for
                        // the current process when no console is attached.
                        if unsafe { AllocConsole().is_ok() } {
                            allocated_new = true;
                        }
                    }
                }

                if let Some(hwnd) = has_console_window() {
                    if allocated_new {
                        // SAFETY: `w!("PhoneCam Debug Console")` is a static null-terminated
                        // UTF-16 string literal; `SetConsoleTitleW` reads it synchronously.
                        unsafe {
                            let _ = SetConsoleTitleW(w!("PhoneCam Debug Console"));
                        }
                        disable_close_button(hwnd);
                    }
                    // SAFETY: `hwnd` is a valid console window handle; `ShowWindow`
                    // with `SW_SHOW` displays it safely.
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOW);
                    }
                    CONSOLE_ALLOCATED.store(true, Ordering::Release);
                    CONSOLE_VISIBLE.store(true, Ordering::Release);
                }
            } else {
                if let Some(hwnd) = has_console_window() {
                    // SAFETY: `hwnd` is a valid console window handle; `ShowWindow`
                    // with `SW_SHOW` restores visibility safely.
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOW);
                    }
                }
                CONSOLE_VISIBLE.store(true, Ordering::Release);
            }
        } else {
            CONSOLE_VISIBLE.store(false, Ordering::Release);
            if CONSOLE_ALLOCATED.load(Ordering::Acquire) {
                if let Some(hwnd) = has_console_window() {
                    // SAFETY: `hwnd` is a valid console window handle; `ShowWindow`
                    // with `SW_HIDE` hides the console without freeing it.
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
            }
        }
    }

    fn write_handle(handle: HANDLE, bytes: &[u8]) -> bool {
        let mut total_written = 0usize;
        while total_written < bytes.len() {
            let chunk = &bytes[total_written..];
            let mut written = 0u32;
            // SAFETY: `handle` is an open Win32 console/file handle, `chunk` is a
            // valid readable slice, and `written` is a valid stack mutable u32.
            let ok = unsafe { WriteFile(handle, Some(chunk), Some(&mut written), None).is_ok() };
            if !ok || written == 0 {
                return false;
            }
            total_written += written as usize;
        }
        true
    }

    pub fn write_line(bytes: &[u8]) {
        if bytes.is_empty() || !super::is_visible() {
            return;
        }
        let _guard = CONSOLE_WRITE_LOCK.lock();
        if !super::is_visible() {
            return;
        }

        // SAFETY: `GetStdHandle(STD_ERROR_HANDLE)` returns the process's current
        // standard error Win32 handle (or null / `INVALID_HANDLE_VALUE`).
        let stderr_handle = unsafe { GetStdHandle(STD_ERROR_HANDLE) }.ok();
        if let Some(handle) = stderr_handle.filter(|h| !h.is_invalid() && !h.0.is_null()) {
            if write_handle(handle, bytes) {
                return;
            }
        }

        // Fallback to opening `CONOUT$` directly after `AllocConsole()` / `AttachConsole()`.
        // SAFETY: `w!("CONOUT$")` is a static null-terminated UTF-16 string; if
        // `CreateFileW` succeeds with a valid handle, we write synchronously and
        // immediately close it via `CloseHandle`.
        unsafe {
            if let Ok(conout) = CreateFileW(
                w!("CONOUT$"),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            ) {
                if !conout.is_invalid() && conout != INVALID_HANDLE_VALUE {
                    let _ = write_handle(conout, bytes);
                    let _ = CloseHandle(conout);
                }
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn set_visible(_visible: bool, _try_attach_parent: bool) {}
    pub fn write_line(_bytes: &[u8]) {}
}

/// Shows or hides the debug console window.
///
/// When showing for the first time:
/// - If `try_attach_parent` is `true`, attempts `AttachConsole(ATTACH_PARENT_PROCESS)`
///   first (for `--console` launches from an existing terminal).
/// - Otherwise (or if attaching fails), allocates a dedicated console with
///   `AllocConsole()` and disables the `[X]` close button so closing the console
///   window cannot terminate the application and active virtual camera.
pub fn set_visible(visible: bool, try_attach_parent: bool) {
    imp::set_visible(visible, try_attach_parent);
}

/// Writes formatted tracing bytes to the active debug console when visible.
pub fn write_line(bytes: &[u8]) {
    imp::write_line(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_line_noop_when_not_visible() {
        let was_visible = is_visible();
        CONSOLE_VISIBLE.store(false, Ordering::Release);
        write_line(b"should not panic or fail\n");
        CONSOLE_VISIBLE.store(was_visible, Ordering::Release);
    }
}
