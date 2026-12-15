//! Port -> process listing (IP Helper) and file-lock detection (Restart Manager).
use std::ffi::c_void;
use std::net::{Ipv4Addr, Ipv6Addr};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows_sys::Win32::System::RestartManager::{
    RmEndSession, RmGetList, RmRegisterResources, RmStartSession, RM_PROCESS_INFO,
};

const AF_INET: u32 = 2;
const AF_INET6: u32 = 23;

pub struct PortRow {
    pub proto: &'static str,
    pub local: String,
    pub remote: String,
    pub state: &'static str,
    pub pid: u32,
}

fn fetch(f: impl Fn(*mut c_void, *mut u32) -> u32) -> Vec<u8> {
    let mut size = 0u32;
    f(std::ptr::null_mut(), &mut size);
    for _ in 0..5 {
        let mut buf = vec![0u8; size as usize + 4096];
        let mut sz = buf.len() as u32;
        let r = f(buf.as_mut_ptr() as *mut c_void, &mut sz);
        if r == 0 {
            return buf;
        }
        size = sz.max(size) * 2;
    }
    Vec::new()
}

fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_ne_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn port(v: u32) -> u16 {
    u16::from_be((v & 0xffff) as u16)
}

fn v4(addr: u32, p: u16) -> String {
    format!("{}:{}", Ipv4Addr::from(addr.to_le_bytes()), p)
}

fn v6(b: &[u8], p: u16) -> String {
    let mut a = [0u8; 16];
    a.copy_from_slice(&b[..16]);
    format!("[{}]:{}", Ipv6Addr::from(a), p)
}

fn tcp_state(s: u32) -> &'static str {
    match s {
        1 => "CLOSED",
        2 => "LISTEN",
        3 => "SYN_SENT",
        4 => "SYN_RCVD",
        5 => "ESTABLISHED",
        6 => "FIN_WAIT1",
        7 => "FIN_WAIT2",
        8 => "CLOSE_WAIT",
        9 => "CLOSING",
        10 => "LAST_ACK",
        11 => "TIME_WAIT",
        _ => "—",
    }
}

pub fn list_ports() -> Vec<PortRow> {
    let mut out = Vec::new();
    unsafe {
        // TCP v4: dwState, localAddr, localPort, remoteAddr, remotePort, pid (24 bytes)
        let b = fetch(|p, s| GetExtendedTcpTable(p, s, 0, AF_INET, TCP_TABLE_OWNER_PID_ALL, 0));
        if b.len() >= 4 {
            let n = rd32(&b, 0) as usize;
            for i in 0..n {
                let o = 4 + i * 24;
                if o + 24 > b.len() {
                    break;
                }
                let st = rd32(&b, o);
                let remote = if st == 2 {
                    "*".to_string()
                } else {
                    v4(rd32(&b, o + 12), port(rd32(&b, o + 16)))
                };
                out.push(PortRow {
                    proto: "TCP",
                    local: v4(rd32(&b, o + 4), port(rd32(&b, o + 8))),
                    remote,
                    state: tcp_state(st),
                    pid: rd32(&b, o + 20),
                });
            }
        }
        // TCP v6: localAddr[16], scope, localPort, remoteAddr[16], scope, remotePort, state, pid (56 bytes)
        let b = fetch(|p, s| GetExtendedTcpTable(p, s, 0, AF_INET6, TCP_TABLE_OWNER_PID_ALL, 0));
        if b.len() >= 4 {
            let n = rd32(&b, 0) as usize;
            for i in 0..n {
                let o = 4 + i * 56;
                if o + 56 > b.len() {
                    break;
                }
                let st = rd32(&b, o + 48);
                let remote = if st == 2 {
                    "*".to_string()
                } else {
                    v6(&b[o + 24..], port(rd32(&b, o + 44)))
                };
                out.push(PortRow {
                    proto: "TCP6",
                    local: v6(&b[o..], port(rd32(&b, o + 20))),
                    remote,
                    state: tcp_state(st),
                    pid: rd32(&b, o + 52),
                });
            }
        }
        // UDP v4: localAddr, localPort, pid (12 bytes)
        let b = fetch(|p, s| GetExtendedUdpTable(p, s, 0, AF_INET, UDP_TABLE_OWNER_PID, 0));
        if b.len() >= 4 {
            let n = rd32(&b, 0) as usize;
            for i in 0..n {
                let o = 4 + i * 12;
                if o + 12 > b.len() {
                    break;
                }
                out.push(PortRow {
                    proto: "UDP",
                    local: v4(rd32(&b, o), port(rd32(&b, o + 4))),
                    remote: "*".into(),
                    state: "—",
                    pid: rd32(&b, o + 8),
                });
            }
        }
        // UDP v6: localAddr[16], scope, localPort, pid (28 bytes)
        let b = fetch(|p, s| GetExtendedUdpTable(p, s, 0, AF_INET6, UDP_TABLE_OWNER_PID, 0));
        if b.len() >= 4 {
            let n = rd32(&b, 0) as usize;
            for i in 0..n {
                let o = 4 + i * 28;
                if o + 28 > b.len() {
                    break;
                }
                out.push(PortRow {
                    proto: "UDP6",
                    local: v6(&b[o..], port(rd32(&b, o + 20))),
                    remote: "*".into(),
                    state: "—",
                    pid: rd32(&b, o + 24),
                });
            }
        }
    }
    out
}

// ---------------- file locks ----------------

pub struct LockRow {
    pub pid: u32,
    pub app: String,
    pub kind: &'static str,
    pub target: String,
}

const MAX_FILES: usize = 3000;

fn collect_files(path: &str) -> Vec<String> {
    let p = std::path::Path::new(path);
    let Ok(meta) = std::fs::symlink_metadata(p) else { return Vec::new() };
    if !meta.is_dir() {
        return vec![path.to_string()];
    }
    let mut out = Vec::new();
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path().to_string_lossy().into_owned());
                if out.len() >= MAX_FILES {
                    return out;
                }
            }
        }
    }
    out
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn from_wide(a: &[u16]) -> String {
    let n = a.iter().position(|&c| c == 0).unwrap_or(a.len());
    String::from_utf16_lossy(&a[..n])
}

/// Which processes hold the given files/folders open? One Restart Manager session per target.
pub fn file_lockers(targets: &[String]) -> Vec<LockRow> {
    let mut out: Vec<LockRow> = Vec::new();
    for target in targets {
        let files = collect_files(target);
        if files.is_empty() {
            continue;
        }
        let wfiles: Vec<Vec<u16>> = files.iter().map(|f| wide(f)).collect();
        let ptrs: Vec<*const u16> = wfiles.iter().map(|w| w.as_ptr()).collect();
        unsafe {
            let mut handle = 0u32;
            let mut key = [0u16; 33];
            if RmStartSession(&mut handle, 0, key.as_mut_ptr()) != 0 {
                continue;
            }
            if RmRegisterResources(handle, ptrs.len() as u32, ptrs.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null()) == 0 {
                let (mut needed, mut count, mut reasons) = (0u32, 0u32, 0u32);
                RmGetList(handle, &mut needed, &mut count, std::ptr::null_mut(), &mut reasons);
                if needed > 0 {
                    let mut info: Vec<RM_PROCESS_INFO> = vec![std::mem::zeroed(); needed as usize];
                    count = needed;
                    if RmGetList(handle, &mut needed, &mut count, info.as_mut_ptr(), &mut reasons) == 0 {
                        for p in info.iter().take(count as usize) {
                            let kind = match p.ApplicationType {
                                1 | 2 => "앱",
                                3 => "서비스",
                                4 => "탐색기",
                                5 => "콘솔",
                                1000 => "시스템",
                                _ => "기타",
                            };
                            let app = from_wide(&p.strAppName);
                            let svc = from_wide(&p.strServiceShortName);
                            out.push(LockRow {
                                pid: p.Process.dwProcessId,
                                app: if app.is_empty() { svc } else { app },
                                kind,
                                target: target.clone(),
                            });
                        }
                    }
                }
            }
            RmEndSession(handle);
        }
    }
    out
}
