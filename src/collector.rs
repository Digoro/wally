use crate::gpu::GpuSampler;
use std::collections::{HashMap, HashSet};
use crate::history::{self, History};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[derive(Clone, Default)]
pub struct Row {
    pub pid: u32,
    pub name: String,
    pub exe: Arc<str>,
    pub cpu: f32,      // % of total CPU
    pub mem: u64,      // bytes
    pub disk: u64,     // bytes/s (read + write)
    pub gpu: f32,      // %
    pub gpu_mem: u64,  // bytes
    pub app: bool,     // owns a visible top-level window
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub rows: Vec<Row>,
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub disk: u64,
    pub gpu: f32,
    pub gpu_available: bool,
}

pub struct Shared {
    pub snap: Mutex<Option<Snapshot>>,
    /// UI sets this false when the window is minimized -> slower sampling.
    pub active: AtomicBool,
    pub kill_queue: Mutex<Vec<u32>>,
    /// Sampling period while the window is visible.
    pub interval_ms: AtomicU32,
    pub retention: AtomicU64,
    pub hist: Mutex<History>,
}

pub fn new_shared(interval_ms: u32, retention: u64) -> Arc<Shared> {
    Arc::new(Shared {
        snap: Mutex::new(None),
        active: AtomicBool::new(true),
        kill_queue: Mutex::new(Vec::new()),
        interval_ms: AtomicU32::new(interval_ms),
        retention: AtomicU64::new(retention),
        hist: Mutex::new(History::new(retention)),
    })
}

/// Start the sampling thread. `notify` is called (from that thread) after every new snapshot.
pub fn start(shared: Arc<Shared>, notify: impl Fn() + Send + 'static) {
    std::thread::spawn(move || run(notify, shared));
}

fn run(notify: impl Fn(), shared: Arc<Shared>) {
    let kind = ProcessRefreshKind::nothing().with_cpu().with_memory().with_disk_usage().with_exe(UpdateKind::OnlyIfNotSet);
    let mut sys = System::new().expect("sysinfo");
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    let ncpu = sys.cpus().len().max(1) as f32;

    let mut gpu = GpuSampler::new();
    let mut last = Instant::now();
    let mut exe_cache: HashMap<u32, Arc<str>> = HashMap::new();
    let mut tick = 0u32;

    loop {
        let active = shared.active.load(Ordering::Relaxed);
        let cfg_ms = shared.interval_ms.load(Ordering::Relaxed);
        let wait = Duration::from_millis(if active { cfg_ms as u64 } else { 4000 });
        let t0 = Instant::now();
        // first pass: only a short settle time so the list fills immediately
        let wait = if tick == 0 { Duration::from_millis(300) } else { wait };
        while t0.elapsed() < wait {
            std::thread::sleep(Duration::from_millis(100));
            // react quickly to a changed interval or a restore from minimized
            if shared.interval_ms.load(Ordering::Relaxed) != cfg_ms || shared.active.load(Ordering::Relaxed) != active {
                break;
            }
        }

        for pid in shared.kill_queue.lock().unwrap().drain(..) {
            if let Some(p) = sys.process(sysinfo::Pid::from_u32(pid)) {
                p.kill();
            }
        }

        let dt = last.elapsed().as_secs_f64().max(0.001);
        last = Instant::now();

        sys.refresh_cpu_usage();
        sys.refresh_memory();
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        let g = gpu.sample();
        let app_pids = window_pids();

        let mut snap = Snapshot {
            cpu: sys.global_cpu_usage(),
            mem_used: sys.used_memory(),
            mem_total: sys.total_memory(),
            gpu: g.total_util,
            gpu_available: g.available,
            ..Default::default()
        };
        tick += 1;
        if tick % 30 == 0 {
            exe_cache.retain(|pid, _| sys.process(sysinfo::Pid::from_u32(*pid)).is_some());
        }
        snap.rows.reserve(sys.processes().len());
        for (pid, p) in sys.processes() {
            let pid = pid.as_u32();
            let du = p.disk_usage();
            let gu = g.per_pid.get(&pid).copied().unwrap_or_default();
            let row = Row {
                pid,
                name: p.name().to_string_lossy().into_owned(),
                exe: exe_cache
                    .entry(pid)
                    .or_insert_with(|| {
                        Arc::from(p.exe().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default())
                    })
                    .clone(),
                cpu: p.cpu_usage() / ncpu,
                mem: p.memory(),
                disk: ((du.read_bytes + du.written_bytes) as f64 / dt) as u64,
                gpu: gu.util,
                gpu_mem: gu.mem,
                app: app_pids.contains(&pid),
            };
            snap.disk += row.disk;
            snap.rows.push(row);
        }
        {
            let used = if snap.mem_total > 0 { snap.mem_used as f32 / snap.mem_total as f32 * 100.0 } else { 0.0 };
            let sys = [snap.cpu, used, snap.disk as f32, if snap.gpu_available { snap.gpu } else { 0.0 }];
            let mut h = shared.hist.lock().unwrap();
            h.set_retention(shared.retention.load(Ordering::Relaxed));
            h.add(
                history::now_secs(),
                sys,
                snap.rows.iter().filter(|r| r.pid != 0).map(|r| (r.name.as_str(), [r.cpu, r.mem as f32, r.disk as f32, r.gpu])),
            );
        }
        *shared.snap.lock().unwrap() = Some(snap);
        notify();
    }
}


/// PIDs owning a visible, un-cloaked, non-tool top-level window (what Task Manager calls "Apps").
fn window_pids() -> HashSet<u32> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::Graphics::Dwm::DwmGetWindowAttribute;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> i32 {
        unsafe {
            let set = &mut *(lp as *mut HashSet<u32>);
            if IsWindowVisible(hwnd) == 0 || !GetWindow(hwnd, GW_OWNER).is_null() {
                return 1;
            }
            if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0 {
                return 1;
            }
            if GetWindowTextLengthW(hwnd) == 0 {
                return 1;
            }
            let mut cloaked: u32 = 0;
            DwmGetWindowAttribute(hwnd, 14, &mut cloaked as *mut u32 as *mut c_void, 4);
            if cloaked != 0 {
                return 1;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != 0 {
                set.insert(pid);
            }
            1
        }
    }
    let mut set = HashSet::new();
    unsafe {
        EnumWindows(Some(cb), &mut set as *mut HashSet<u32> as LPARAM);
    }
    set
}
