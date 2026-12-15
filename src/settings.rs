//! User settings, persisted as simple key=value lines in %APPDATA%\Wally\settings.txt.
use std::path::PathBuf;

pub const INTERVALS: [u32; 4] = [1000, 1500, 2000, 5000];

#[derive(Clone, Copy)]
pub struct Alert {
    pub on: bool,
    pub th: u32,
}

#[derive(Clone)]
pub struct Settings {
    pub dark: bool,
    pub interval_ms: u32,
    /// 0 = 1 hour, 1 = 24 hours, 2 = 7 days
    pub retention: u8,
    /// system CPU, system memory, system GPU, single-process CPU
    pub alerts: [Alert; 4],
}

pub fn retention_secs(r: u8) -> u64 {
    [3600u64, 86_400, 604_800][r.min(2) as usize]
}

/// %APPDATA%\Wally, resolved via the shell (not the changeable APPDATA env var).
pub fn dir() -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_RoamingAppData, SHGetKnownFolderPath};
    unsafe {
        let mut p: *mut u16 = std::ptr::null_mut();
        if SHGetKnownFolderPath(&FOLDERID_RoamingAppData, 0, std::ptr::null_mut(), &mut p) < 0 || p.is_null() {
            return None;
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        CoTaskMemFree(p as *const _);
        Some(PathBuf::from(s).join("Wally"))
    }
}

/// True if `p` exists and is a symlink/junction (reparse point). Used to refuse following planted links.
pub fn is_link(p: &std::path::Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(p).map_or(false, |m| m.file_attributes() & 0x400 != 0)
}

/// Data dir, created if needed, only if neither it nor `file` is a link.
pub fn safe_file(file: &str) -> Option<PathBuf> {
    let d = dir()?;
    let _ = std::fs::create_dir_all(&d);
    let f = d.join(file);
    if is_link(&d) || is_link(&f) {
        return None;
    }
    Some(f)
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            dark: false,
            interval_ms: 1500,
            retention: 1,
            alerts: [
                Alert { on: true, th: 90 },
                Alert { on: true, th: 90 },
                Alert { on: false, th: 95 },
                Alert { on: false, th: 80 },
            ],
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        let mut s = Settings::default();
        let Some(path) = safe_file("settings.txt") else { return s };
        let Ok(text) = std::fs::read_to_string(path) else { return s };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "theme" => s.dark = v == "dark",
                "interval" => {
                    if let Ok(n) = v.parse::<u32>() {
                        if INTERVALS.contains(&n) {
                            s.interval_ms = n;
                        }
                    }
                }
                "retention" => {
                    if let Ok(n) = v.parse::<u8>() {
                        s.retention = n.min(2);
                    }
                }
                _ => {
                    if let Some(i) = k.strip_prefix("alert").and_then(|r| r.parse::<usize>().ok()) {
                        if i < 4 {
                            if let Some((on, th)) = v.split_once(',') {
                                s.alerts[i].on = on == "1";
                                if let Ok(n) = th.parse::<u32>() {
                                    s.alerts[i].th = n.clamp(5, 100);
                                }
                            }
                        }
                    }
                }
            }
        }
        s
    }

    pub fn save(&self) {
        let Some(path) = safe_file("settings.txt") else { return };
        let mut out = format!(
            "theme={}\ninterval={}\nretention={}\n",
            if self.dark { "dark" } else { "light" },
            self.interval_ms,
            self.retention
        );
        for (i, a) in self.alerts.iter().enumerate() {
            out.push_str(&format!("alert{}={},{}\n", i, a.on as u8, a.th));
        }
        let _ = std::fs::write(path, out);
    }
}
