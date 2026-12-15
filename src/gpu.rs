//! Per-process GPU usage via PDH ("GPU Engine" / "GPU Process Memory" counters).
//! Same data source as Windows Task Manager; works for any GPU vendor, no admin needed.
use std::collections::HashMap;

type Handle = isize;

#[repr(C)]
struct FmtValue {
    status: u32,
    _pad: u32,
    value: f64,
}

#[repr(C)]
struct Item {
    name: *const u16,
    value: FmtValue,
}

#[link(name = "pdh")]
unsafe extern "system" {
    fn PdhOpenQueryW(src: *const u16, user: usize, q: *mut Handle) -> u32;
    fn PdhAddEnglishCounterW(q: Handle, path: *const u16, user: usize, c: *mut Handle) -> u32;
    fn PdhCollectQueryData(q: Handle) -> u32;
    fn PdhGetFormattedCounterArrayW(
        c: Handle,
        fmt: u32,
        size: *mut u32,
        count: *mut u32,
        buf: *mut Item,
    ) -> u32;
    fn PdhCloseQuery(q: Handle) -> u32;
}

const PDH_FMT_DOUBLE: u32 = 0x200;
const PDH_MORE_DATA: u32 = 0x800007D2;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

struct Query {
    q: Handle,
    engine: Handle,
    mem: Handle,
}

impl Query {
    fn new() -> Option<Self> {
        unsafe {
            let mut q = 0;
            if PdhOpenQueryW(std::ptr::null(), 0, &mut q) != 0 {
                return None;
            }
            let (mut engine, mut mem) = (0, 0);
            let e = PdhAddEnglishCounterW(
                q,
                wide(r"\GPU Engine(*)\Utilization Percentage").as_ptr(),
                0,
                &mut engine,
            );
            let m = PdhAddEnglishCounterW(
                q,
                wide(r"\GPU Process Memory(*)\Dedicated Usage").as_ptr(),
                0,
                &mut mem,
            );
            if e != 0 || m != 0 {
                PdhCloseQuery(q);
                return None;
            }
            PdhCollectQueryData(q);
            Some(Self { q, engine, mem })
        }
    }

    fn collect(&self) -> bool {
        unsafe { PdhCollectQueryData(self.q) == 0 }
    }

    /// Returns (instance name, value) pairs for a counter.
    fn read(&self, counter: Handle) -> Vec<(String, f64)> {
        unsafe {
            let (mut size, mut count) = (0u32, 0u32);
            let r = PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                std::ptr::null_mut(),
            );
            if r != PDH_MORE_DATA || size == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u64; size as usize / 8 + 1];
            let r = PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                buf.as_mut_ptr() as *mut Item,
            );
            if r != 0 {
                return Vec::new();
            }
            let items = std::slice::from_raw_parts(buf.as_ptr() as *const Item, count as usize);
            items
                .iter()
                .filter(|i| i.value.status == 0)
                .map(|i| {
                    let mut len = 0;
                    while *i.name.add(len) != 0 {
                        len += 1;
                    }
                    let name = String::from_utf16_lossy(std::slice::from_raw_parts(i.name, len));
                    (name, i.value.value)
                })
                .collect()
        }
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.q);
        }
    }
}

#[derive(Default, Clone, Copy)]
pub struct GpuUsage {
    pub util: f32,
    pub mem: u64,
}

#[derive(Default)]
pub struct GpuSample {
    pub per_pid: HashMap<u32, GpuUsage>,
    /// Overall GPU utilization (busiest engine type, like Task Manager).
    pub total_util: f32,
    pub available: bool,
}

pub struct GpuSampler {
    main: Option<Query>,
    pending: Option<Query>,
    ticks: u32,
}

impl GpuSampler {
    pub fn new() -> Self {
        Self { main: Query::new(), pending: None, ticks: 0 }
    }

    pub fn sample(&mut self) -> GpuSample {
        self.ticks += 1;
        // Wildcard counters only see instances present at creation; refresh periodically.
        if let Some(p) = &self.pending {
            if p.collect() {
                self.main = self.pending.take();
            }
        } else if self.ticks % 8 == 0 {
            self.pending = Query::new();
        }

        let Some(q) = &self.main else {
            return GpuSample::default();
        };
        if !q.collect() {
            return GpuSample::default();
        }
        let mut out = GpuSample { available: true, ..Default::default() };
        let mut per_eng: HashMap<String, f64> = HashMap::new();
        for (name, v) in q.read(q.engine) {
            let Some(pid) = parse_pid(&name) else { continue };
            out.per_pid.entry(pid).or_default().util += v as f32;
            let eng = name.rsplit("engtype_").next().unwrap_or("").to_string();
            *per_eng.entry(eng).or_default() += v;
        }
        for (name, v) in q.read(q.mem) {
            if let Some(pid) = parse_pid(&name) {
                out.per_pid.entry(pid).or_default().mem += v as u64;
            }
        }
        out.total_util = per_eng.values().cloned().fold(0.0, f64::max).min(100.0) as f32;
        out
    }
}

fn parse_pid(name: &str) -> Option<u32> {
    name.strip_prefix("pid_")?.split('_').next()?.parse().ok()
}
