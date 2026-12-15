//! Per-process actions used by the context menu.
use std::ptr::null;
use windows_sys::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HWND};
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Threading::{OpenProcess, SetPriorityClass};
use windows_sys::Win32::UI::Shell::ShellExecuteW;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(h: HANDLE) -> i32;
    fn NtResumeProcess(h: HANDLE) -> i32;
}

const PROCESS_SET_INFORMATION: u32 = 0x0200;
const PROCESS_SUSPEND_RESUME: u32 = 0x0800;

pub const PRIO_LOW: u32 = 0x0000_4000; // BELOW_NORMAL
pub const PRIO_NORMAL: u32 = 0x0000_0020;
pub const PRIO_HIGH: u32 = 0x0000_8000; // ABOVE_NORMAL

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Suspend (or resume) a process. Returns true if it worked.
pub fn set_suspended(pid: u32, suspend: bool) -> bool {
    unsafe {
        let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
        if h.is_null() {
            return false;
        }
        let r = if suspend { NtSuspendProcess(h) } else { NtResumeProcess(h) };
        CloseHandle(h);
        r >= 0
    }
}

pub fn set_priority(pid: u32, class: u32) -> bool {
    unsafe {
        let h = OpenProcess(PROCESS_SET_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let ok = SetPriorityClass(h, class) != 0;
        CloseHandle(h);
        ok
    }
}

pub fn is_elevated() -> bool {
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return false;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut n = 0u32;
        let ok = GetTokenInformation(tok, TokenElevation, &mut e as *mut _ as *mut _, std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut n);
        CloseHandle(tok);
        ok != 0 && e.TokenIsElevated != 0
    }
}

/// Start a new elevated copy of this exe (UAC prompt). True if the user accepted.
pub fn relaunch_elevated() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = exe.to_string_lossy().into_owned();
    unsafe { ShellExecuteW(std::ptr::null_mut(), wide("runas").as_ptr(), wide(&exe).as_ptr(), null(), null(), 1) as usize > 32 }
}

/// Killing these crashes Windows.
pub fn is_critical(name: &str) -> bool {
    const C: [&str; 8] = ["csrss.exe", "wininit.exe", "winlogon.exe", "smss.exe", "services.exe", "lsass.exe", "system", "registry"];
    C.iter().any(|c| name.eq_ignore_ascii_case(c))
}

/// Show a file in Explorer (selected), or open a folder.
pub fn open_location(path: &str) {
    if path.is_empty() || path.contains('"') {
        return;
    }
    let is_dir = std::path::Path::new(path).is_dir();
    let args = if is_dir { format!("\"{path}\"") } else { format!("/select,\"{path}\"") };
    unsafe {
        ShellExecuteW(std::ptr::null_mut(), wide("open").as_ptr(), wide("explorer.exe").as_ptr(), wide(&args).as_ptr(), null(), 1);
    }
}

pub fn copy_text(hwnd: HWND, s: &str) {
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return;
        }
        EmptyClipboard();
        let w = wide(s);
        let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
        if !h.is_null() {
            let p = GlobalLock(h) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                GlobalUnlock(h);
                if SetClipboardData(13, h).is_null() {
                    GlobalFree(h);
                }
            } else {
                GlobalFree(h);
            }
        }
        CloseClipboard();
    }
}
