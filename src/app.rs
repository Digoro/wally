//! Wally front end (Slint). All UI state lives in `App` on the UI thread; the Slint markup is in ui/*.slint.
use crate::collector::{self, Row, Shared, Snapshot};
use crate::history;
use crate::icons::Icons;
use crate::ops;
use crate::settings::{self, Settings, INTERVALS};
use crate::tools::{self, LockRow, PortRow};
use slint::{Color, ComponentHandle, Image, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

slint::include_modules!();

const RANGES: [(&str, u64); 3] = [("1시간", 3600), ("24시간", 86_400), ("7일", 604_800)];
const METRIC_NAME: [&str; 4] = ["CPU", "메모리", "디스크", "GPU"];

// ------------------------------------------------------------------ formatting

fn fmt_bytes(b: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < 3 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

fn fmt_rate(b: u64) -> String {
    if b == 0 { "0".into() } else { format!("{}/s", fmt_bytes(b)) }
}

fn fmt_metric(m: usize, v: f32, per_proc: bool) -> String {
    match m {
        0 | 3 => format!("{v:.1}%"),
        1 => {
            if per_proc { fmt_bytes(v as u64) } else { format!("{v:.0}%") }
        }
        _ => fmt_rate(v as u64),
    }
}

fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + (m <= 2) as i64, m, d)
}

fn fmt_time(ts: u64, tz: i64, with_date: bool) -> String {
    let t = ts as i64 + tz;
    let (days, sec) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    let (_, m, d) = civil(days);
    let (hh, mm) = (sec / 3600, (sec % 3600) / 60);
    if with_date { format!("{m}/{d} {hh:02}:{mm:02}") } else { format!("{hh:02}:{mm:02}") }
}

fn target_label(t: &str) -> String {
    std::path::Path::new(t).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| t.to_string())
}

fn port_of(s: &str) -> u32 {
    s.rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(0)
}

/// Heat-cell tint: the metric colour at an alpha proportional to the value (as in the design).
fn heat(rgb: (u8, u8, u8), v: f32, max: f32, dark: bool) -> Color {
    let a = (v / max).clamp(0.0, 1.0) * if dark { 0.34 } else { 0.26 } * 255.0;
    Color::from_argb_u8(a as u8, rgb.0, rgb.1, rgb.2)
}

// ------------------------------------------------------------------ process table model

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Name,
    Pid,
    Cpu,
    Mem,
    Disk,
    Gpu,
}
const SORTS: [Sort; 6] = [Sort::Name, Sort::Pid, Sort::Cpu, Sort::Mem, Sort::Disk, Sort::Gpu];

struct GRow {
    pid: u32,
    name: String,
    exe: Arc<str>,
    c: [String; 4],
    hay: String,
    target: String,
    key: String,
}

struct Disp {
    key: String,
    pid: u32,
    name: String,
    exe: Arc<str>,
    cpu: f32,
    mem: u64,
    disk: u64,
    gpu: f32,
    count: usize,
    depth: u8,
    pids: Vec<u32>,
    header: bool,
}

impl Disp {
    fn leaf(r: &Row, depth: u8) -> Self {
        Self {
            key: format!("p:{}", r.pid),
            pid: r.pid,
            name: r.name.clone(),
            exe: r.exe.clone(),
            cpu: r.cpu,
            mem: r.mem,
            disk: r.disk,
            gpu: r.gpu,
            count: 1,
            depth,
            pids: vec![r.pid],
            header: false,
        }
    }
    fn header(title: &str, n: usize) -> Self {
        Self {
            key: String::from("h:"),
            pid: 0,
            name: title.to_string(),
            exe: Arc::from(""),
            cpu: 0.0,
            mem: 0,
            disk: 0,
            gpu: 0.0,
            count: n,
            depth: 0,
            pids: Vec::new(),
            header: true,
        }
    }
    fn group(rows: &[&Row]) -> Self {
        let mut d = Self::leaf(rows[0], 0);
        d.key = format!("g:{}", rows[0].name.to_lowercase());
        d.count = rows.len();
        d.cpu = rows.iter().map(|r| r.cpu).sum();
        d.mem = rows.iter().map(|r| r.mem).sum();
        d.disk = rows.iter().map(|r| r.disk).sum();
        d.gpu = rows.iter().map(|r| r.gpu).sum();
        d.pid = rows.iter().map(|r| r.pid).min().unwrap_or(0);
        d.pids = rows.iter().map(|r| r.pid).collect();
        if let Some(r) = rows.iter().find(|r| !r.exe.is_empty()) {
            d.exe = r.exe.clone();
        }
        d
    }
}

fn cmp_disp(sort: Sort, x: &Disp, y: &Disp) -> std::cmp::Ordering {
    use std::cmp::Ordering::Equal;
    match sort {
        Sort::Name => x.name.to_lowercase().cmp(&y.name.to_lowercase()),
        Sort::Pid => x.pid.cmp(&y.pid),
        Sort::Cpu => x.cpu.partial_cmp(&y.cpu).unwrap_or(Equal),
        Sort::Mem => x.mem.cmp(&y.mem),
        Sort::Disk => x.disk.cmp(&y.disk),
        Sort::Gpu => x.gpu.partial_cmp(&y.gpu).unwrap_or(Equal),
    }
}

fn build_section(rows: &[&Row], sort: Sort, desc: bool, expanded: &HashSet<String>) -> (Vec<Disp>, usize) {
    let mut by: HashMap<String, Vec<&Row>> = HashMap::new();
    for r in rows {
        by.entry(r.name.to_lowercase()).or_default().push(r);
    }
    let mut groups: Vec<(String, Disp, Vec<&Row>)> = by
        .into_iter()
        .map(|(k, v)| {
            let d = if v.len() > 1 { Disp::group(&v) } else { Disp::leaf(v[0], 0) };
            (k, d, v)
        })
        .collect();
    let n = groups.len();
    groups.sort_by(|a, b| a.0.cmp(&b.0));
    let mut heads: Vec<Disp> = Vec::new();
    let mut rest: Vec<(String, Vec<&Row>)> = Vec::new();
    for (k, d, v) in groups {
        heads.push(d);
        rest.push((k, v));
    }
    let mut order: Vec<usize> = (0..heads.len()).collect();
    order.sort_by(|&i, &j| {
        let o = cmp_disp(sort, &heads[i], &heads[j]);
        if desc { o.reverse() } else { o }
    });
    let mut slots: Vec<Option<Disp>> = heads.into_iter().map(Some).collect();
    let mut out = Vec::new();
    for i in order {
        let d = slots[i].take().unwrap();
        let open = d.count > 1 && expanded.contains(&rest[i].0);
        out.push(d);
        if open {
            let mut kids: Vec<Disp> = rest[i].1.iter().map(|r| Disp::leaf(r, 1)).collect();
            kids.sort_by(|a, b| {
                let o = cmp_disp(sort, a, b);
                if desc { o.reverse() } else { o }
            });
            out.extend(kids);
        }
    }
    (out, n)
}

/// What a context-menu action acts on.
#[derive(Clone)]
struct Target {
    pids: Vec<u32>,
    name: String,
    exe: String,
    cells: Vec<String>, // ports: local, remote
    file_target: String,
}

// ------------------------------------------------------------------ app state

struct App {
    ui: Weak<AppWindow>,
    shared: Arc<Shared>,
    snap: Snapshot,
    cfg: Settings,
    hwnd: isize,
    view: i32,
    sort: Sort,
    desc: bool,
    expanded: HashSet<String>,
    filters: [String; 2],
    rows: Vec<Disp>,
    grows: Vec<GRow>,
    ports_raw: Vec<PortRow>,
    locks_raw: Vec<LockRow>,
    lock_targets: Vec<String>,
    gsort: [(usize, bool); 2],
    // history
    hist_range: usize,
    hist_metric: usize,
    hist_sel: Option<f32>,
    hist_series: Vec<Option<[f32; 4]>>,
    hist_now: u64,
    tz: i64,
    // alerts / toast
    alert_streak: [u32; 4],
    alert_last: [Option<Instant>; 4],
    toast_timer: Timer,
    // menu
    menu: Option<(i32, usize)>,
    sel: Option<String>,
    scroll_nonce: i32,
    icons: Icons,
    m_procs: Rc<VecModel<UProc>>,
    m_ports: Rc<VecModel<UPort>>,
    m_files: Rc<VecModel<UFile>>,
    m_chips: Rc<VecModel<SharedString>>,
    m_cards: Rc<VecModel<UCard>>,
    m_rank: Rc<VecModel<URank>>,
    m_xl: Rc<VecModel<SharedString>>,
    m_stats: Rc<VecModel<SharedString>>,
    m_alerts: Rc<VecModel<UAlert>>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Run `f` with the app state. Skips (returns None) if the state is already borrowed, e.g. when a
/// modal dialog pumps messages while a callback is still running.
fn app<R>(f: impl FnOnce(&mut App, &AppWindow) -> R) -> Option<R> {
    APP.with(|a| {
        let mut g = a.try_borrow_mut().ok()?;
        let app = g.as_mut()?;
        let ui = app.ui.upgrade()?;
        Some(f(app, &ui))
    })
}

const ALERT_DEFS: [(&str, &str); 4] = [
    ("CPU 사용률", "시스템 전체 CPU 사용률이 기준 이상일 때"),
    ("메모리 사용률", "시스템 메모리 사용률이 기준 이상일 때"),
    ("GPU 사용률", "GPU 사용률이 기준 이상일 때"),
    ("프로세스 CPU", "하나의 프로세스가 CPU를 기준 이상 쓸 때"),
];

fn interval_label(ms: u32) -> String {
    if ms % 1000 == 0 { format!("{}초", ms / 1000) } else { format!("{:.1}초", ms as f32 / 1000.0) }
}

impl App {
    fn dark(&self) -> bool {
        self.cfg.dark
    }

    /// Search terms: split on commas/whitespace; a row matches if it contains ANY term.
    fn filter(&self) -> Vec<String> {
        let raw = match self.view {
            0 | 1 => self.filters[self.view as usize].to_lowercase(),
            _ => String::new(),
        };
        raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).filter(|t| !t.is_empty()).map(String::from).collect()
    }

    fn apply_frame(&self) {
        use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
        if self.hwnd == 0 {
            return;
        }
        let dark: i32 = self.cfg.dark as i32;
        // COLORREF is 0x00BBGGRR: #09090b -> 0x000b0909, #fafafa -> 0x00fafafa
        let cap: u32 = if self.cfg.dark { 0x000b_0909 } else { 0x00fa_fafa };
        unsafe {
            DwmSetWindowAttribute(self.hwnd as _, 20, &dark as *const i32 as *const _, 4);
            DwmSetWindowAttribute(self.hwnd as _, 35, &cap as *const u32 as *const _, 4);
        }
    }

    // ---------------------------------------------------------------- table data

    fn rebuild_procs(&mut self) {
        let needle = self.filter();
        let filtered: Vec<&Row> = self
            .snap
            .rows
            .iter()
            .filter(|r| needle.is_empty() || {
                let n = r.name.to_lowercase();
                let p = r.pid.to_string();
                needle.iter().any(|t| n.contains(t.as_str()) || p.contains(t.as_str()))
            })
            .collect();
        // A program counts as an "app" if any of its processes owns a window.
        let app_names: HashSet<String> = filtered.iter().filter(|r| r.app).map(|r| r.name.to_lowercase()).collect();
        let (apps, bg): (Vec<&Row>, Vec<&Row>) = filtered.iter().copied().partition(|r| app_names.contains(&r.name.to_lowercase()));
        let mut out: Vec<Disp> = Vec::new();
        for (title, set) in [("앱", apps), ("백그라운드 프로세스", bg)] {
            if set.is_empty() {
                continue;
            }
            let (items, n) = build_section(&set, self.sort, self.desc, &self.expanded);
            out.push(Disp::header(title, n));
            out.extend(items);
        }
        self.rows = out;
    }

    fn rebuild_generic(&mut self) {
        let needle = self.filter();
        let info: HashMap<u32, (String, Arc<str>)> = self.snap.rows.iter().map(|r| (r.pid, (r.name.clone(), r.exe.clone()))).collect();
        let name_of = |pid: u32, fallback: &str| -> (String, Arc<str>) {
            match info.get(&pid) {
                Some((n, e)) => (n.clone(), e.clone()),
                None => {
                    let n = if pid == 0 {
                        "System Idle Process".to_string()
                    } else if !fallback.is_empty() {
                        fallback.to_string()
                    } else {
                        format!("PID {pid}")
                    };
                    (n, Arc::from(""))
                }
            }
        };
        let mut rows: Vec<GRow> = Vec::new();
        if self.view == 1 {
            for p in &self.ports_raw {
                let (name, exe) = name_of(p.pid, "");
                let c = [p.proto.to_string(), p.local.clone(), p.remote.clone(), p.state.to_string()];
                let hay = format!("{} {} {} {} {} {}", name, p.pid, c[0], c[1], c[2], c[3]).to_lowercase();
                let key = format!("{}|{}|{}|{}", p.pid, c[0], c[1], c[2]);
                rows.push(GRow { pid: p.pid, name, exe, c, hay, target: String::new(), key });
            }
        } else {
            for f in &self.locks_raw {
                let (name, exe) = name_of(f.pid, &f.app);
                let c = [f.kind.to_string(), f.target.clone(), String::new(), String::new()];
                let hay = format!("{} {} {} {} {}", name, f.app, f.pid, c[0], c[1]).to_lowercase();
                let key = format!("{}|{}|{}", f.pid, c[0], c[1]);
                rows.push(GRow { pid: f.pid, name, exe, c, hay, target: f.target.clone(), key });
            }
        }
        if !needle.is_empty() {
            rows.retain(|r| needle.iter().any(|t| r.hay.contains(t.as_str())));
        }
        let (col, desc) = self.gsort[(self.view - 1) as usize];
        let ports = self.view == 1;
        rows.sort_by(|a, b| {
            let o = match col {
                0 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                1 => a.pid.cmp(&b.pid),
                c => {
                    // ports: 2 proto, 3 local, 4 remote, 5 state; files: 2 kind, 3 target
                    let (x, y) = (&a.c[c - 2], &b.c[c - 2]);
                    if ports && (c == 3 || c == 4) {
                        port_of(x).cmp(&port_of(y)).then_with(|| x.cmp(y))
                    } else {
                        x.to_lowercase().cmp(&y.to_lowercase())
                    }
                }
            };
            if desc { o.reverse() } else { o }
        });
        self.grows = rows;
    }

    /// Recompute the data for the current view and push it into the UI models.
    fn refresh(&mut self, ui: &AppWindow) {
        match self.view {
            0 => {
                self.rebuild_procs();
                self.push_procs();
            }
            1 | 2 => {
                self.rebuild_generic();
                self.push_generic();
            }
            _ => {}
        }
        let _ = ui;
    }

    fn push_procs(&mut self) {
        let dark = self.dark();
        let gpu_ok = self.snap.gpu_available;
        let mut v: Vec<UProc> = Vec::with_capacity(self.rows.len());
        for d in &self.rows {
            if d.header {
                v.push(UProc {
                    selected: false,
                    kind: 0,
                    open: false,
                    icon: Image::default(),
                    has_icon: false,
                    ini: "".into(),
                    name: d.name.clone().into(),
                    sub: format!("· {}", d.count).into(),
                    pid: "".into(),
                    cpu: "".into(),
                    mem: "".into(),
                    disk: "".into(),
                    gpu: "".into(),
                    cpu_bg: Color::default(),
                    mem_bg: Color::default(),
                    disk_bg: Color::default(),
                    gpu_bg: Color::default(),
                });
                continue;
            }
            let group = d.count > 1 && d.depth == 0;
            let kind = if d.depth == 1 { 2 } else if group { 1 } else { 3 };
            let open = group && self.expanded.contains(&d.key[2..]);
            let (icon, has_icon, ini) = self.icons.lookup(&d.exe, &d.name);
            v.push(UProc {
                selected: self.sel.as_deref() == Some(d.key.as_str()),
                kind,
                open,
                icon,
                has_icon,
                ini,
                name: d.name.clone().into(),
                sub: if group { format!("({})", d.count).into() } else { "".into() },
                pid: if group { "".into() } else { d.pid.to_string().into() },
                cpu: format!("{:.1}%", d.cpu).into(),
                mem: fmt_bytes(d.mem).into(),
                disk: fmt_rate(d.disk).into(),
                gpu: if gpu_ok && d.gpu > 0.0 { format!("{:.1}%", d.gpu).into() } else { "-".into() },
                cpu_bg: heat((59, 130, 246), d.cpu, 15.0, dark),
                mem_bg: heat((168, 85, 247), d.mem as f32, 2.4e9, dark),
                disk_bg: heat((34, 197, 94), d.disk as f32, 2.0e6, dark),
                gpu_bg: heat((249, 115, 22), d.gpu, 10.0, dark),
            });
        }
        self.m_procs.set_vec(v);
    }

    fn push_generic(&mut self) {
        if self.view == 1 {
            let mut v: Vec<UPort> = Vec::with_capacity(self.grows.len());
            for g in &self.grows {
                let (state, live): (String, bool) = match g.c[3].as_str() {
                    "ESTABLISHED" => ("연결됨".into(), true),
                    "LISTEN" => ("대기".into(), false),
                    "—" => ("수신".into(), false),
                    s => (s.to_string(), false),
                };
                let (icon, has_icon, ini) = self.icons.lookup(&g.exe, &g.name);
                v.push(UPort {
                    selected: self.sel.as_deref() == Some(g.key.as_str()),
                    icon,
                    has_icon,
                    ini,
                    name: g.name.clone().into(),
                    pid: g.pid.to_string().into(),
                    proto: g.c[0].clone().into(),
                    local: g.c[1].clone().into(),
                    remote: if g.c[2] == "*" { "-".into() } else { g.c[2].clone().into() },
                    state: state.into(),
                    live,
                });
            }
            self.m_ports.set_vec(v);
        } else {
            let mut v: Vec<UFile> = Vec::with_capacity(self.grows.len());
            for g in &self.grows {
                let (icon, has_icon, ini) = self.icons.lookup(&g.exe, &g.name);
                v.push(UFile {
                    selected: self.sel.as_deref() == Some(g.key.as_str()),
                    icon,
                    has_icon,
                    ini,
                    name: g.name.clone().into(),
                    pid: g.pid.to_string().into(),
                    kind: g.c[0].clone().into(),
                    target: g.c[1].clone().into(),
                });
            }
            self.m_files.set_vec(v);
        }
    }

    fn push_chips(&self, ui: &AppWindow) {
        self.m_chips.set_vec(self.lock_targets.iter().map(|t| SharedString::from(target_label(t))).collect::<Vec<_>>());
        ui.set_files_free(!self.lock_targets.is_empty() && self.locks_raw.is_empty());
    }

    fn push_cards(&self, _ui: &AppWindow) {
        let s = &self.snap;
        let gb = 1073741824.0;
        let mem_pct = s.mem_used as f32 / s.mem_total.max(1) as f32;
        let disk = fmt_rate(s.disk);
        let (dv, du) = match disk.split_once(' ') {
            Some((a, b)) => (a.to_string(), b.to_string()),
            None => (disk.clone(), String::new()),
        };
        let cards = vec![
            UCard { value: format!("{:.0}", s.cpu).into(), unit: "%".into(), pct: s.cpu / 100.0 },
            UCard { value: format!("{:.1}", s.mem_used as f64 / gb).into(), unit: format!("/ {:.0} GB", s.mem_total as f64 / gb).into(), pct: mem_pct },
            UCard { value: dv.into(), unit: du.into(), pct: (s.disk as f32 / 100_000_000.0).min(1.0) },
            if s.gpu_available {
                UCard { value: format!("{:.0}", s.gpu).into(), unit: "%".into(), pct: s.gpu / 100.0 }
            } else {
                UCard { value: "N/A".into(), unit: "".into(), pct: 0.0 }
            },
        ];
        self.m_cards.set_vec(cards);
    }

    fn push_sort(&self, ui: &AppWindow) {
        let (col, desc) = match self.view {
            0 => (SORTS.iter().position(|s| *s == self.sort).unwrap_or(2), self.desc),
            1 | 2 => self.gsort[(self.view - 1) as usize],
            _ => (0, false),
        };
        ui.set_sort_col(col as i32);
        ui.set_sort_desc(desc);
    }

    fn push_status(&self, ui: &AppWindow) {
        ui.set_status(format!("수집 중 · {}", interval_label(self.cfg.interval_ms)).into());
    }

    fn push_settings(&self, ui: &AppWindow) {
        ui.set_s_interval(INTERVALS.iter().position(|&m| m == self.cfg.interval_ms).unwrap_or(1) as i32);
        ui.set_s_retention(self.cfg.retention as i32);
        let v: Vec<UAlert> = (0..4)
            .map(|i| UAlert {
                label: ALERT_DEFS[i].0.into(),
                desc: ALERT_DEFS[i].1.into(),
                th: format!("{}% 이상", self.cfg.alerts[i].th).into(),
                on: self.cfg.alerts[i].on,
            })
            .collect();
        self.m_alerts.set_vec(v);
    }

    // ---------------------------------------------------------------- navigation

    fn set_view(&mut self, ui: &AppWindow, v: i32) {
        self.view = v;
        self.menu = None;
        self.sel = None;
        match v {
            1 => {
                self.ports_raw = tools::list_ports();
                self.gsort[0] = (3, false);
            }
            2 => self.gsort[1] = (0, false),
            3 => self.hist_refresh(ui),
            _ => {}
        }
        ui.set_view(v);
        ui.set_query(if v <= 1 { self.filters[v as usize].clone().into() } else { SharedString::default() });
        ui.set_query_hint(if v == 0 { "프로세스 이름, PID 검색 (쉼표/공백으로 다중)" } else { "포트 번호 또는 프로세스" }.into());
        self.push_sort(ui);
        self.refresh(ui);
    }

    fn add_targets(&mut self, ui: &AppWindow, paths: Vec<String>) {
        for p in paths {
            if !self.lock_targets.iter().any(|t| t.eq_ignore_ascii_case(&p)) {
                self.lock_targets.push(p);
            }
        }
        self.rescan(ui);
        if self.view != 2 {
            self.set_view(ui, 2);
        }
    }

    fn rescan(&mut self, ui: &AppWindow) {
        self.locks_raw = tools::file_lockers(&self.lock_targets);
        self.push_chips(ui);
        if self.view == 2 {
            self.refresh(ui);
        }
    }

    // ---------------------------------------------------------------- history

    fn hist_refresh(&mut self, ui: &AppWindow) {
        let m = self.hist_metric;
        let (_, range) = RANGES[self.hist_range];
        let now = history::now_secs();
        let npts = ((range / history::BUCKET) as usize).min(240);
        let half = (range / 24).max(120) as f64;
        let (from, to) = match self.hist_sel {
            Some(f) => {
                let center = (now - range) as f64 + f as f64 * range as f64;
                ((center - half).max(0.0) as u64, (center + half) as u64)
            }
            None => (now - range, now + history::BUCKET),
        };
        let (series, rank, nb) = {
            let h = self.shared.hist.lock().unwrap();
            let series = h.series(now, range, npts);
            let (rank, nb) = h.ranking(from, to, m, 40);
            (series, rank, nb)
        };
        self.hist_series = series;
        self.hist_now = now;
        let n = self.hist_series.len().max(1);

        // scales: CPU / memory / GPU share a % axis, disk is scaled to its own peak
        let peak = |k: usize| self.hist_series.iter().flatten().map(|v| v[k]).fold(0.0f32, f32::max);
        let pct_peak = peak(0).max(peak(1)).max(peak(3));
        let pct_top = [20.0f32, 40.0, 60.0, 80.0, 100.0].into_iter().find(|c| pct_peak * 1.1 <= *c).unwrap_or(100.0);
        let disk_top = {
            let mut u = 100_000.0f32;
            let out;
            'o: loop {
                for k in [1.0f32, 2.0, 5.0] {
                    if peak(2) * 1.1 <= u * k {
                        out = u * k;
                        break 'o;
                    }
                }
                u *= 10.0;
            }
            out
        };
        let aspect = ui.get_h_aspect().clamp(1.0, 20.0);
        let vbw = 1000.0 * aspect;
        ui.set_h_vbw(vbw);
        let path = |k: usize, top: f32| -> String {
            let mut s = String::new();
            let mut pen = false;
            for (i, v) in self.hist_series.iter().enumerate() {
                match v {
                    Some(v) => {
                        let x = vbw * (i as f32 + 0.5) / n as f32;
                        let y = 1000.0 - 1000.0 * (v[k] / top).clamp(0.0, 1.0);
                        s.push_str(&format!("{}{:.1} {:.1} ", if pen { "L" } else { "M" }, x, y));
                        pen = true;
                    }
                    None => pen = false,
                }
            }
            s
        };
        ui.set_h_cpu(path(0, pct_top).into());
        ui.set_h_mem(path(1, pct_top).into());
        ui.set_h_disk(path(2, disk_top).into());
        ui.set_h_gpu(path(3, pct_top).into());
        let present: Vec<f32> = self.hist_series.iter().flatten().map(|v| v[m]).collect();
        ui.set_h_has_data(!present.is_empty());
        ui.set_h_range(self.hist_range as i32);
        ui.set_h_metric(m as i32);

        let start = now.saturating_sub(range);
        let dated = self.hist_range == 2;
        self.m_xl.set_vec(
            (0..3u64).map(|k| SharedString::from(fmt_time(start + range * k / 2, self.tz, dated))).collect::<Vec<_>>(),
        );
        let (a, b) = match self.hist_sel {
            Some(f) => {
                let h = half as f32 / range as f32;
                ((f - h).max(0.0), (f + h).min(1.0))
            }
            None => (-1.0, -1.0),
        };
        ui.set_h_sel_a(a);
        ui.set_h_sel_b(b);
        let with_date = self.hist_range > 0;
        let when = match self.hist_sel {
            Some(f) => {
                let center = start as f64 + f as f64 * range as f64;
                format!("{} ~ {}", fmt_time((center - half) as u64, self.tz, with_date), fmt_time((center + half) as u64, self.tz, with_date))
            }
            None => format!("최근 {} 전체", RANGES[self.hist_range].0),
        };
        ui.set_h_caption(
            if self.hist_sel.is_some() {
                format!("선택: {when}")
            } else {
                "그래프를 클릭하면 그 시간대 랭킹을 볼 수 있어요. CPU·메모리·GPU는 같은 % 축, 디스크는 기간 내 최대값 기준이에요.".to_string()
            }
            .into(),
        );

        // stats for the selected metric
        let vmax = present.iter().cloned().fold(0.0f32, f32::max);
        let avg = if present.is_empty() { 0.0 } else { present.iter().sum::<f32>() / present.len() as f32 };
        let cur = present.last().copied().unwrap_or(0.0);
        ui.set_h_stats_title(format!("{} 통계", METRIC_NAME[m]).into());
        self.m_stats.set_vec(vec![fmt_metric(m, avg, false).into(), fmt_metric(m, vmax, false).into(), fmt_metric(m, cur, false).into()]);

        // ranking
        ui.set_h_rank_title(format!("가장 많이 쓴 프로세스 · {}", METRIC_NAME[m]).into());
        ui.set_h_rank_sub(format!("{when} · {} 평균 · {nb}분 데이터", METRIC_NAME[m]).into());
        let exe: HashMap<&str, Arc<str>> = self.snap.rows.iter().map(|r| (r.name.as_str(), r.exe.clone())).collect();
        let top: Vec<&(Arc<str>, f32)> = rank.iter().take(10).collect();
        let max = top.first().map(|x| x.1).unwrap_or(1.0).max(0.0001);
        let mut v = Vec::new();
        for (i, (name, val)) in top.into_iter().enumerate() {
            let e = exe.get(&**name).cloned().unwrap_or_else(|| Arc::from(""));
            let (icon, has_icon, ini) = self.icons.lookup(&e, name);
            v.push(URank { n: (i + 1).to_string().into(), icon, has_icon, ini, name: name.to_string().into(), w: val / max, v: fmt_metric(m, *val, true).into() });
        }
        self.m_rank.set_vec(v);
    }

    fn hist_hover(&self, ui: &AppWindow, f: f32) {
        let n = self.hist_series.len().max(1);
        let i = ((f.clamp(0.0, 0.9999) * n as f32) as usize).min(n - 1);
        ui.set_h_hover_x((i as f32 + 0.5) / n as f32);
        let (_, range) = RANGES[self.hist_range];
        let start = self.hist_now.saturating_sub(range);
        let ts = start + (range as f32 * (i as f32 + 0.5) / n as f32) as u64;
        let tip = match self.hist_series.get(i).copied().flatten() {
            Some(v) => format!(
                "{}\nCPU {}\n메모리 {}\n디스크 {}\nGPU {}",
                fmt_time(ts, self.tz, self.hist_range > 0),
                fmt_metric(0, v[0], false),
                fmt_metric(1, v[1], false),
                fmt_metric(2, v[2], false),
                fmt_metric(3, v[3], false)
            ),
            None => String::new(),
        };
        ui.set_h_tip(tip.into());
        ui.set_h_hover_on(true);
    }

    // ---------------------------------------------------------------- alerts

    fn check_alerts(&mut self, ui: &AppWindow) {
        let now = Instant::now();
        let mem_pct = if self.snap.mem_total > 0 { self.snap.mem_used as f32 / self.snap.mem_total as f32 * 100.0 } else { 0.0 };
        let top = self
            .snap
            .rows
            .iter()
            .filter(|r| r.pid != 0)
            .max_by(|a, b| a.cpu.partial_cmp(&b.cpu).unwrap_or(std::cmp::Ordering::Equal))
            .map(|r| (r.cpu, r.name.clone()));
        let vals: [Option<f32>; 4] = [Some(self.snap.cpu), Some(mem_pct), self.snap.gpu_available.then_some(self.snap.gpu), top.as_ref().map(|t| t.0)];
        let mut fire: Option<(usize, f32)> = None;
        for i in 0..4 {
            let a = self.cfg.alerts[i];
            match vals[i] {
                Some(v) if a.on && v >= a.th as f32 => {
                    self.alert_streak[i] += 1;
                    let cool = self.alert_last[i].map_or(true, |t| now.duration_since(t).as_secs() >= 120);
                    if self.alert_streak[i] >= 3 && cool && fire.is_none() {
                        fire = Some((i, v));
                    }
                }
                _ => self.alert_streak[i] = 0,
            }
        }
        let Some((i, v)) = fire else { return };
        self.alert_streak[i] = 0;
        self.alert_last[i] = Some(now);
        let th = self.cfg.alerts[i].th;
        let (title, msg) = match i {
            0 => ("CPU 사용률이 높아요".to_string(), format!("{v:.0}% 사용 중 · 기준 {th}%")),
            1 => ("메모리 사용률이 높아요".to_string(), format!("{v:.0}% 사용 중 · 기준 {th}%")),
            2 => ("GPU 사용률이 높아요".to_string(), format!("{v:.0}% 사용 중 · 기준 {th}%")),
            _ => ("한 프로세스가 CPU를 많이 써요".to_string(), format!("{} · {v:.0}% (기준 {th}%)", top.map(|t| t.1).unwrap_or_default())),
        };
        ui.set_toast_title(title.into());
        ui.set_toast_msg(msg.into());
        ui.set_toast_on(true);
        let weak = self.ui.clone();
        self.toast_timer.start(TimerMode::SingleShot, Duration::from_secs(6), move || {
            if let Some(u) = weak.upgrade() {
                u.set_toast_on(false);
            }
        });
        unsafe {
            use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
            use windows_sys::Win32::UI::WindowsAndMessaging::{FlashWindowEx, GetForegroundWindow, FLASHWINFO, FLASHW_ALL, FLASHW_TIMERNOFG, MB_ICONWARNING};
            MessageBeep(MB_ICONWARNING);
            if self.hwnd != 0 && GetForegroundWindow() as isize != self.hwnd {
                let fi = FLASHWINFO { cbSize: std::mem::size_of::<FLASHWINFO>() as u32, hwnd: self.hwnd as _, dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG, uCount: 3, dwTimeout: 0 };
                FlashWindowEx(&fi);
            }
        }
    }

    // ---------------------------------------------------------------- menu

    /// Key of the row at `i` in the current view (None for section headers / out of range).
    fn key_at(&self, i: usize) -> Option<String> {
        if self.view == 0 {
            let d = self.rows.get(i)?;
            if d.header { None } else { Some(d.key.clone()) }
        } else {
            self.grows.get(i).map(|g| g.key.clone())
        }
    }

    fn sel_index(&self) -> Option<usize> {
        let k = self.sel.as_ref()?;
        if self.view == 0 {
            self.rows.iter().position(|d| !d.header && &d.key == k)
        } else {
            self.grows.iter().position(|g| &g.key == k)
        }
    }

    fn row_count(&self) -> usize {
        if self.view == 0 { self.rows.len() } else { self.grows.len() }
    }

    fn select(&mut self, ui: &AppWindow, i: usize) {
        if let Some(k) = self.key_at(i) {
            self.sel = Some(k);
            self.refresh(ui);
        }
    }

    /// Move the selection by `delta` rows (skipping section headers) and scroll it into view.
    fn move_sel(&mut self, ui: &AppWindow, delta: i32) {
        let n = self.row_count() as i32;
        if n == 0 {
            return;
        }
        let mut i = match self.sel_index() {
            Some(c) => c as i32 + delta,
            None => if delta > 0 { 0 } else { n - 1 },
        };
        while i >= 0 && i < n && self.key_at(i as usize).is_none() {
            i += delta;
        }
        if i < 0 || i >= n {
            return;
        }
        self.sel = self.key_at(i as usize);
        self.refresh(ui);
        self.scroll_nonce += 1;
        ui.set_scroll_to(i);
        ui.set_scroll_nonce(self.scroll_nonce);
    }

    fn target(&self, kind: i32, row: usize) -> Option<Target> {
        if kind == 0 {
            let d = self.rows.get(row)?;
            if d.header {
                return None;
            }
            Some(Target { pids: d.pids.clone(), name: d.name.clone(), exe: d.exe.to_string(), cells: vec![], file_target: String::new() })
        } else {
            let d = self.grows.get(row)?;
            Some(Target { pids: vec![d.pid], name: d.name.clone(), exe: d.exe.to_string(), cells: vec![d.c[1].clone(), d.c[2].clone()], file_target: d.target.clone() })
        }
    }
}

// ------------------------------------------------------------------ dialogs / OS helpers

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn msg_yes_no(hwnd: isize, text: &str, title: &str, warn: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONQUESTION, MB_ICONWARNING, MB_YESNO};
    let icon = if warn { MB_ICONWARNING } else { MB_ICONQUESTION };
    unsafe { MessageBoxW(hwnd as _, wide(text).as_ptr(), wide(title).as_ptr(), MB_YESNO | icon) == IDYES }
}

fn msg_warn(hwnd: isize, text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
    unsafe {
        MessageBoxW(hwnd as _, wide(text).as_ptr(), wide("Wally").as_ptr(), MB_OK | MB_ICONWARNING);
    }
}

fn pick_files(hwnd: isize) -> Vec<String> {
    use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OPENFILENAMEW};
    unsafe {
        let mut buf = vec![0u16; 65536];
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = hwnd as _;
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER | OFN_ALLOWMULTISELECT;
        if GetOpenFileNameW(&mut ofn) == 0 {
            return Vec::new();
        }
        // "dir\0file1\0file2\0\0" for several files, "full path\0\0" for one
        let mut parts: Vec<String> = Vec::new();
        let mut start = 0;
        for i in 0..buf.len() {
            if buf[i] == 0 {
                if i == start {
                    break;
                }
                parts.push(String::from_utf16_lossy(&buf[start..i]));
                start = i + 1;
            }
        }
        if parts.len() > 1 {
            let dir = parts[0].clone();
            parts[1..].iter().map(|f| format!("{}\\{}", dir.trim_end_matches('\\'), f)).collect()
        } else {
            parts
        }
    }
}

fn kill_dialog(hwnd: isize, shared: &Arc<Shared>, pids: &[u32], name: &str) {
    let pids: Vec<u32> = pids.iter().copied().filter(|p| *p > 4).collect();
    if pids.is_empty() {
        return;
    }
    let mut msg = if pids.len() > 1 {
        format!("{name} 프로세스 {}개를 모두 종료할까요?", pids.len())
    } else {
        format!("{name} (PID {}) 을(를) 종료할까요?", pids[0])
    };
    if ops::is_critical(name) {
        msg.push_str("\n\n⚠ 핵심 시스템 프로세스예요. 종료하면 Windows가 멈추거나 재부팅될 수 있어요.");
    }
    if msg_yes_no(hwnd, &msg, "프로세스 종료", true) {
        shared.kill_queue.lock().unwrap().extend(pids);
    }
}

// ------------------------------------------------------------------ drag & drop (Win32 subclass)

unsafe extern "system" fn drop_proc(hwnd: *mut core::ffi::c_void, msg: u32, wp: usize, lp: isize, _id: usize, _d: usize) -> isize {
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, DragFinish, DragQueryFileW};
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_DROPFILES;
    unsafe {
        if msg == WM_DROPFILES {
            let h = wp as *mut core::ffi::c_void;
            let n = DragQueryFileW(h, 0xFFFF_FFFF, std::ptr::null_mut(), 0);
            let mut paths = Vec::new();
            for i in 0..n {
                let len = DragQueryFileW(h, i, std::ptr::null_mut(), 0);
                let mut buf = vec![0u16; len as usize + 1];
                DragQueryFileW(h, i, buf.as_mut_ptr(), len + 1);
                let p = String::from_utf16_lossy(&buf[..len as usize]);
                // paths from other processes are untrusted: must exist, no quote injection
                if !p.contains('"') && std::path::Path::new(&p).exists() {
                    paths.push(p);
                }
            }
            DragFinish(h);
            if !paths.is_empty() {
                let _ = slint::invoke_from_event_loop(move || {
                    app(|a, ui| a.add_targets(ui, paths));
                });
            }
            return 0;
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

fn window_hwnd(ui: &AppWindow) -> Option<isize> {
    use slint::winit_030::{winit::raw_window_handle::{HasWindowHandle, RawWindowHandle}, WinitWindowAccessor};
    ui.window().with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    })?
}

fn hook_drop(hwnd: isize) {
    use windows_sys::Win32::UI::Shell::{DragAcceptFiles, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{ChangeWindowMessageFilterEx, MSGFLT_ALLOW, WM_DROPFILES};
    unsafe {
        SetWindowSubclass(hwnd as _, Some(drop_proc), 1, 0);
        DragAcceptFiles(hwnd as _, 1);
        // when elevated, Explorer (not elevated) may only send drops if allowed explicitly
        for m in [WM_DROPFILES, 0x0049u32] {
            ChangeWindowMessageFilterEx(hwnd as _, m, MSGFLT_ALLOW, std::ptr::null_mut());
        }
    }
}

// ------------------------------------------------------------------ data tick

fn on_data() {
    app(|a, ui| {
        let taken = a.shared.snap.lock().unwrap().take();
        let Some(snap) = taken else { return };
        a.snap = snap;
        if a.view == 1 {
            a.ports_raw = tools::list_ports();
        }
        a.push_cards(ui);
        a.refresh(ui);
        if a.view == 3 {
            a.hist_refresh(ui);
        }
        a.check_alerts(ui);
    });
}

// ------------------------------------------------------------------ wiring

fn do_menu_action(id: i32) {
    let ctx = app(|a, _| {
        let (k, r) = a.menu?;
        Some((a.target(k, r)?, a.hwnd, a.shared.clone()))
    })
    .flatten();
    let Some((tg, hwnd, shared)) = ctx else { return };
    let pids: Vec<u32> = tg.pids.iter().copied().filter(|p| *p > 4).collect();
    match id {
        1 => kill_dialog(hwnd, &shared, &tg.pids, &tg.name),
        2 => {
            let m = format!("{} 을(를) 일시 중지할까요?\n재개하기 전까지 응답하지 않게 돼요.", tg.name);
            if msg_yes_no(hwnd, &m, "일시 중지", false) {
                let ok = pids.iter().filter(|p| ops::set_suspended(**p, true)).count();
                if ok < pids.len() {
                    msg_warn(hwnd, &format!("{}개 중 {}개만 일시 중지했어요.", pids.len(), ok));
                }
            }
        }
        3 => {
            for p in &pids {
                ops::set_suspended(*p, false);
            }
        }
        41 | 42 | 43 => {
            let class = match id {
                41 => ops::PRIO_LOW,
                42 => ops::PRIO_NORMAL,
                _ => ops::PRIO_HIGH,
            };
            let ok = pids.iter().filter(|p| ops::set_priority(**p, class)).count();
            if ok < pids.len() {
                msg_warn(hwnd, &format!("{}개 중 {}개만 우선순위를 바꿨어요.", pids.len(), ok));
            }
        }
        5 => ops::open_location(&tg.exe),
        6 => ops::copy_text(hwnd as _, &tg.exe),
        7 => ops::copy_text(hwnd as _, &pids.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", ")),
        8 => ops::copy_text(hwnd as _, &tg.name),
        9 => ops::copy_text(hwnd as _, tg.cells.first().map(|s| s.as_str()).unwrap_or("")),
        10 => ops::copy_text(hwnd as _, tg.cells.get(1).map(|s| s.as_str()).unwrap_or("")),
        11 => ops::open_location(&tg.file_target),
        12 => {
            app(|a, ui| {
                if let Some(i) = a.lock_targets.iter().position(|t| *t == tg.file_target) {
                    let t = a.lock_targets.remove(i);
                    a.locks_raw.retain(|r| r.target != t);
                    a.push_chips(ui);
                    a.refresh(ui);
                }
            });
        }
        _ => {}
    }
}


fn wire(ui: &AppWindow) {
    ui.on_nav(|v| {
        app(|a, ui| a.set_view(ui, v));
    });
    ui.on_search(|t| {
        app(|a, ui| {
            if a.view <= 1 {
                a.filters[a.view as usize] = t.to_string();
                a.refresh(ui);
            }
        });
    });
    ui.on_sort(|c| {
        app(|a, ui| {
            let c = c as usize;
            match a.view {
                0 => {
                    if a.sort == SORTS[c] {
                        a.desc = !a.desc;
                    } else {
                        a.sort = SORTS[c];
                        a.desc = c != 0;
                    }
                }
                1 | 2 => {
                    let g = &mut a.gsort[(a.view - 1) as usize];
                    if g.0 == c {
                        g.1 = !g.1;
                    } else {
                        *g = (c, false);
                    }
                }
                _ => {}
            }
            a.push_sort(ui);
            a.refresh(ui);
        });
    });
    ui.on_toggle_group(|i| {
        app(|a, ui| {
            let Some(d) = a.rows.get(i as usize) else { return };
            if d.count > 1 && d.depth == 0 && !d.header {
                let k = d.key[2..].to_string();
                if !a.expanded.remove(&k) {
                    a.expanded.insert(k);
                }
                a.refresh(ui);
            }
        });
    });
    ui.on_row_menu(|kind, row| {
        app(|a, ui| {
            a.menu = Some((kind, row as usize));
            if let Some(k) = a.key_at(row as usize) {
                a.sel = Some(k);
                a.refresh(ui);
            }
            if let Some(t) = a.target(kind, row as usize) {
                ui.set_menu_kind(kind);
                ui.set_menu_group(kind == 0 && t.pids.len() > 1);
                ui.set_menu_has_exe(!t.exe.is_empty());
                ui.set_menu_has_target(!t.file_target.is_empty());
                ui.set_menu_can_act(t.pids.iter().any(|p| *p > 4));
            }
        });
    });
    ui.on_menu_action(do_menu_action);
    ui.on_win_drag(|| {
        use slint::winit_030::WinitWindowAccessor;
        app(|_, ui| {
            if !ui.window().is_maximized() {
                ui.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            }
        });
    });
    ui.on_win_resize(|d| {
        use slint::winit_030::{winit::window::ResizeDirection as D, WinitWindowAccessor};
        let dir = [D::West, D::East, D::North, D::South, D::NorthWest, D::NorthEast, D::SouthWest, D::SouthEast][(d as usize).min(7)];
        app(|_, ui| {
            ui.window().with_winit_window(|w| {
                let _ = w.drag_resize_window(dir);
            });
        });
    });
    ui.on_win_min(|| {
        app(|_, ui| ui.window().set_minimized(true));
    });
    ui.on_win_max(|| {
        app(|_, ui| {
            let m = !ui.window().is_maximized();
            ui.window().set_maximized(m);
            ui.set_maximized(m);
        });
    });
    ui.on_win_close(|| {
        let _ = slint::quit_event_loop();
    });
    ui.on_select(|i| {
        app(|a, ui| a.select(ui, i as usize));
    });
    ui.on_key_move(|d| {
        app(|a, ui| a.move_sel(ui, d));
    });
    ui.on_key_enter(|| {
        app(|a, ui| {
            if a.view == 0 {
                if let Some(i) = a.sel_index() {
                    let d = &a.rows[i];
                    if d.count > 1 && d.depth == 0 {
                        let k = d.key[2..].to_string();
                        if !a.expanded.remove(&k) {
                            a.expanded.insert(k);
                        }
                        a.refresh(ui);
                    }
                }
            }
        });
    });
    ui.on_key_delete(|| {
        let ok = app(|a, _| {
            let i = a.sel_index()?;
            let kind = a.view.min(2);
            let t = a.target(kind, i)?;
            if !t.pids.iter().any(|p| *p > 4) {
                return None;
            }
            a.menu = Some((kind, i));
            Some(())
        })
        .flatten();
        if ok.is_some() {
            do_menu_action(1);
        }
    });
    ui.on_key_refresh(|| {
        app(|a, ui| {
            match a.view {
                1 => a.ports_raw = tools::list_ports(),
                2 => a.locks_raw = tools::file_lockers(&a.lock_targets),
                _ => {}
            }
            if a.view == 2 {
                a.push_chips(ui);
            }
            a.refresh(ui);
        });
    });
    ui.on_pick_files(|| {
        let hwnd = app(|a, _| a.hwnd).unwrap_or(0);
        let paths = pick_files(hwnd);
        if !paths.is_empty() {
            app(|a, ui| a.add_targets(ui, paths));
        }
    });
    ui.on_clear_targets(|| {
        app(|a, ui| {
            a.lock_targets.clear();
            a.locks_raw.clear();
            a.push_chips(ui);
            a.refresh(ui);
        });
    });
    ui.on_rescan(|| {
        app(|a, ui| a.rescan(ui));
    });
    ui.on_remove_chip(|i| {
        app(|a, ui| {
            if (i as usize) < a.lock_targets.len() {
                let t = a.lock_targets.remove(i as usize);
                a.locks_raw.retain(|r| r.target != t);
                a.push_chips(ui);
                a.refresh(ui);
            }
        });
    });
    // history
    ui.on_h_pick_range(|i| {
        app(|a, ui| {
            a.hist_range = (i as usize).min(2);
            a.hist_sel = None;
            a.hist_refresh(ui);
        });
    });
    ui.on_h_pick_metric(|i| {
        app(|a, ui| {
            a.hist_metric = (i as usize).min(3);
            a.hist_refresh(ui);
        });
    });
    ui.on_h_chart_click(|f| {
        app(|a, ui| {
            a.hist_sel = Some(f.clamp(0.0, 1.0));
            a.hist_refresh(ui);
        });
    });
    ui.on_h_chart_hover(|f| {
        app(|a, ui| a.hist_hover(ui, f));
    });
    ui.on_h_chart_leave(|| {
        app(|_, ui| ui.set_h_hover_on(false));
    });
    ui.on_h_clear_sel(|| {
        app(|a, ui| {
            a.hist_sel = None;
            a.hist_refresh(ui);
        });
    });
    // settings
    ui.on_set_theme(|d| {
        app(|a, ui| {
            a.cfg.dark = d;
            ui.global::<T>().set_dark(d);
            a.apply_frame();
            a.cfg.save();
            a.refresh(ui); // heat tints depend on the theme
        });
    });
    ui.on_set_interval(|i| {
        app(|a, ui| {
            let ms = INTERVALS[(i as usize).min(INTERVALS.len() - 1)];
            a.cfg.interval_ms = ms;
            a.shared.interval_ms.store(ms, Ordering::Relaxed);
            a.cfg.save();
            a.push_settings(ui);
            a.push_status(ui);
        });
    });
    ui.on_set_retention(|i| {
        app(|a, ui| {
            a.cfg.retention = (i as u8).min(2);
            a.shared.retention.store(settings::retention_secs(a.cfg.retention), Ordering::Relaxed);
            a.cfg.save();
            a.push_settings(ui);
        });
    });
    ui.on_clear_history(|| {
        let ctx = app(|a, _| (a.hwnd, a.shared.clone()));
        let Some((hwnd, shared)) = ctx else { return };
        if msg_yes_no(hwnd, "저장된 기록을 모두 삭제할까요?", "기록 삭제", true) {
            shared.hist.lock().unwrap().clear();
            app(|a, ui| {
                if a.view == 3 {
                    a.hist_refresh(ui);
                }
            });
        }
    });
    ui.on_alert_toggle(|i| {
        app(|a, ui| {
            let i = (i as usize).min(3);
            a.cfg.alerts[i].on = !a.cfg.alerts[i].on;
            a.cfg.save();
            a.push_settings(ui);
        });
    });
    ui.on_alert_delta(|i, d| {
        app(|a, ui| {
            let al = &mut a.cfg.alerts[(i as usize).min(3)];
            al.th = (al.th as i32 + d).clamp(5, 100) as u32;
            a.cfg.save();
            a.push_settings(ui);
        });
    });
    ui.on_elevate(|| {
        if ops::relaunch_elevated() {
            let _ = slint::quit_event_loop();
        }
    });
    ui.on_toast_dismiss(|| {
        app(|_, ui| ui.set_toast_on(false));
    });
}

pub fn run() {
    // panic = "abort" would otherwise die silently; leave a trace for diagnosis.
    std::panic::set_hook(Box::new(|info| {
        if let Some(d) = settings::dir() {
            let _ = std::fs::create_dir_all(&d);
            let _ = std::fs::write(d.join("crash.log"), format!("{info}\n"));
        }
    }));
    let cfg = Settings::load();
    let ui = AppWindow::new().expect("window");
    ui.global::<T>().set_dark(cfg.dark);

    let tz = unsafe {
        use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        let mut tzi: TIME_ZONE_INFORMATION = std::mem::zeroed();
        let id = GetTimeZoneInformation(&mut tzi);
        -((tzi.Bias + if id == 2 { tzi.DaylightBias } else { 0 }) as i64) * 60
    };

    let m_procs: Rc<VecModel<UProc>> = Rc::new(VecModel::default());
    let m_ports: Rc<VecModel<UPort>> = Rc::new(VecModel::default());
    let m_files: Rc<VecModel<UFile>> = Rc::new(VecModel::default());
    let m_chips: Rc<VecModel<SharedString>> = Rc::new(VecModel::default());
    let m_cards: Rc<VecModel<UCard>> = Rc::new(VecModel::default());
    let m_rank: Rc<VecModel<URank>> = Rc::new(VecModel::default());
    let m_xl: Rc<VecModel<SharedString>> = Rc::new(VecModel::default());
    let m_stats: Rc<VecModel<SharedString>> = Rc::new(VecModel::default());
    let m_alerts: Rc<VecModel<UAlert>> = Rc::new(VecModel::default());
    ui.set_procs(ModelRc::from(m_procs.clone()));
    ui.set_ports(ModelRc::from(m_ports.clone()));
    ui.set_files(ModelRc::from(m_files.clone()));
    ui.set_chips(ModelRc::from(m_chips.clone()));
    ui.set_cards(ModelRc::from(m_cards.clone()));
    ui.set_h_rank(ModelRc::from(m_rank.clone()));
    ui.set_h_xlabels(ModelRc::from(m_xl.clone()));
    ui.set_h_stats(ModelRc::from(m_stats.clone()));
    ui.set_s_alerts(ModelRc::from(m_alerts.clone()));

    let elevated = ops::is_elevated();
    ui.set_elevated(elevated);
    ui.set_query_hint("프로세스 이름, PID 검색 (쉼표/공백으로 다중)".into());

    // the collector is started after the event loop is running (it posts back into it)
    let shared = collector::new_shared(cfg.interval_ms, settings::retention_secs(cfg.retention));
    let state = App {
        ui: ui.as_weak(),
        shared,
        snap: Snapshot::default(),
        cfg,
        hwnd: 0,
        view: 0,
        sort: Sort::Cpu,
        desc: true,
        expanded: HashSet::new(),
        filters: [String::new(), String::new()],
        rows: Vec::new(),
        grows: Vec::new(),
        ports_raw: Vec::new(),
        locks_raw: Vec::new(),
        lock_targets: Vec::new(),
        gsort: [(3, false), (0, false)],
        hist_range: 0,
        hist_metric: 0,
        hist_sel: None,
        hist_series: Vec::new(),
        hist_now: 0,
        tz,
        alert_streak: [0; 4],
        alert_last: [None; 4],
        toast_timer: Timer::default(),
        menu: None,
        sel: None,
        scroll_nonce: 0,
        icons: Icons::new(),
        m_procs,
        m_ports,
        m_files,
        m_chips,
        m_cards,
        m_rank,
        m_xl,
        m_stats,
        m_alerts,
    };
    APP.with(|a| *a.borrow_mut() = Some(state));
    wire(&ui);
    app(|a, ui| {
        a.push_settings(ui);
        a.push_status(ui);
        a.push_sort(ui);
    });

    ui.show().expect("show");

    // startup: window handle (needs the event loop), drop hook, CLI args, collector
    let weak = ui.as_weak();
    let boot = Timer::default();
    boot.start(TimerMode::SingleShot, Duration::from_millis(150), move || {
        let Some(ui) = weak.upgrade() else { return };
        {
            use slint::winit_030::{winit::platform::windows::WindowExtWindows, WinitWindowAccessor};
            // our own title bar: keep the native drop shadow / rounded corners
            ui.window().with_winit_window(|w| w.set_undecorated_shadow(true));
        }
        if let Some(h) = window_hwnd(&ui) {
            hook_drop(h);
            app(|a, _| {
                a.hwnd = h;
                a.apply_frame();
            });
        }
        if let Some(shared) = app(|a, _| a.shared.clone()) {
            collector::start(shared, || {
                let _ = slint::invoke_from_event_loop(on_data);
            });
        }
        // usage: wally.exe [--ports] [--history] [--settings] [file-or-folder ...]
        let mut paths = Vec::new();
        let mut first = None;
        for a in std::env::args().skip(1) {
            match a.as_str() {
                "--ports" => first = Some(1),
                "--history" => first = Some(3),
                "--settings" => first = Some(4),
                _ => {
                    if !a.contains('"') && std::path::Path::new(&a).exists() {
                        paths.push(a);
                    }
                }
            }
        }
        app(|a, ui| {
            if !paths.is_empty() {
                a.add_targets(ui, paths);
            } else if let Some(v) = first {
                a.set_view(ui, v);
            }
        });
    });
    std::mem::forget(boot);

    // slow the sampler down while minimized (the collector reads `active`)
    let weak = ui.as_weak();
    let poll = Timer::default();
    poll.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(ui) = weak.upgrade() {
            let min = ui.window().is_minimized();
            ui.set_maximized(ui.window().is_maximized()); // also follows Win+Up / snapping
            app(|a, _| a.shared.active.store(!min, Ordering::Relaxed));
        }
    });
    std::mem::forget(poll);

    slint::run_event_loop().expect("event loop");
}
