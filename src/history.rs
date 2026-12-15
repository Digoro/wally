//! Rolling history of system usage plus the top processes per minute.
//! One bucket per minute; each finished bucket is appended to %APPDATA%\Wally\history.log.
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// [cpu %, memory %, disk bytes/s, gpu %] for the system; [cpu %, bytes, bytes/s, gpu %] per process.
pub type V4 = [f32; 4];
pub const BUCKET: u64 = 60;
const TOP_PER_METRIC: usize = 5;

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Clone)]
pub struct Bucket {
    pub ts: u64,
    pub sys: V4,
    pub top: Vec<(Arc<str>, V4)>,
}

struct Acc {
    ts: u64,
    n: u32,
    sys: [f64; 4],
    procs: HashMap<String, [f64; 4]>,
}

pub struct History {
    buckets: VecDeque<Bucket>,
    acc: Option<Acc>,
    names: HashMap<String, Arc<str>>,
    retention: u64,
    path: Option<PathBuf>,
}

fn clean(n: &str) -> String {
    n.chars().map(|c| if matches!(c, '|' | ';' | ',' | '\n' | '\r') { '_' } else { c }).collect()
}

fn parse_v4(s: &str) -> Option<V4> {
    let mut it = s.split(',');
    let mut v = [0f32; 4];
    for x in v.iter_mut() {
        *x = it.next()?.parse().ok()?;
    }
    Some(v)
}

fn finalize(acc: &Acc, intern: &mut dyn FnMut(&str) -> Arc<str>) -> Bucket {
    let n = acc.n.max(1) as f64;
    let mut pick: HashSet<&str> = HashSet::new();
    for m in 0..4 {
        let mut v: Vec<(&String, f64)> = acc.procs.iter().map(|(k, v)| (k, v[m])).collect();
        v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));
        for (k, val) in v.into_iter().take(TOP_PER_METRIC) {
            if val > 0.0 {
                pick.insert(k.as_str());
            }
        }
    }
    let top = pick
        .into_iter()
        .map(|k| {
            let v = acc.procs[k];
            (intern(k), [(v[0] / n) as f32, (v[1] / n) as f32, (v[2] / n) as f32, (v[3] / n) as f32])
        })
        .collect();
    Bucket {
        ts: acc.ts,
        sys: [
            (acc.sys[0] / n) as f32,
            (acc.sys[1] / n) as f32,
            (acc.sys[2] / n) as f32,
            (acc.sys[3] / n) as f32,
        ],
        top,
    }
}

impl History {
    pub fn new(retention: u64) -> Self {
        let path = crate::settings::safe_file("history.log");
        let mut h = History { buckets: VecDeque::new(), acc: None, names: HashMap::new(), retention, path };
        h.load();
        h
    }

    fn intern(&mut self, n: &str) -> Arc<str> {
        if let Some(a) = self.names.get(n) {
            return a.clone();
        }
        let a: Arc<str> = Arc::from(n);
        self.names.insert(n.to_string(), a.clone());
        a
    }

    fn parse(&mut self, line: &str) -> Option<Bucket> {
        let mut it = line.split('|');
        let ts: u64 = it.next()?.parse().ok()?;
        let sys = parse_v4(it.next()?)?;
        let mut top = Vec::new();
        for e in it.next().unwrap_or("").split(';') {
            if e.is_empty() {
                continue;
            }
            let (name, rest) = e.split_once(',')?;
            top.push((self.intern(name), parse_v4(rest)?));
        }
        Some(Bucket { ts, sys, top })
    }

    fn line(b: &Bucket) -> String {
        let mut s = format!("{}|{:.2},{:.2},{:.0},{:.2}|", b.ts, b.sys[0], b.sys[1], b.sys[2], b.sys[3]);
        for (i, (n, v)) in b.top.iter().enumerate() {
            if i > 0 {
                s.push(';');
            }
            s.push_str(&format!("{},{:.2},{:.0},{:.0},{:.2}", clean(n), v[0], v[1], v[2], v[3]));
        }
        s.push('\n');
        s
    }

    fn load(&mut self) {
        let Some(p) = self.path.clone() else { return };
        let Ok(text) = std::fs::read_to_string(&p) else { return };
        let cutoff = now_secs().saturating_sub(self.retention);
        let mut dropped = false;
        for line in text.lines() {
            match self.parse(line) {
                Some(b) if b.ts >= cutoff => self.buckets.push_back(b),
                _ => dropped = true,
            }
        }
        if dropped {
            self.rewrite();
        }
    }

    fn rewrite(&self) {
        let Some(p) = self.path.as_ref().filter(|p| !crate::settings::is_link(p)) else { return };
        let mut out = String::new();
        for b in &self.buckets {
            out.push_str(&Self::line(b));
        }
        let _ = std::fs::write(p, out);
    }

    fn flush(&mut self) {
        let Some(acc) = self.acc.take() else { return };
        let mut names = std::mem::take(&mut self.names);
        let b = finalize(&acc, &mut |n| {
            if let Some(a) = names.get(n) {
                return a.clone();
            }
            let a: Arc<str> = Arc::from(n);
            names.insert(n.to_string(), a.clone());
            a
        });
        self.names = names;
        if let Some(p) = self.path.as_ref().filter(|p| !crate::settings::is_link(p)) {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = f.write_all(Self::line(&b).as_bytes());
            }
        }
        let cutoff = b.ts.saturating_sub(self.retention);
        self.buckets.push_back(b);
        let mut pruned = false;
        while self.buckets.front().map_or(false, |f| f.ts < cutoff) {
            self.buckets.pop_front();
            pruned = true;
        }
        if pruned && self.buckets.len() % 60 == 0 {
            self.rewrite(); // keep the file from growing without bound
        }
    }

    pub fn set_retention(&mut self, secs: u64) {
        self.retention = secs;
    }

    pub fn add<'a>(&mut self, now: u64, sys: V4, procs: impl Iterator<Item = (&'a str, V4)>) {
        let ts = now - now % BUCKET;
        if self.acc.as_ref().map_or(false, |a| a.ts != ts) {
            self.flush();
        }
        let acc = self.acc.get_or_insert_with(|| Acc { ts, n: 0, sys: [0.0; 4], procs: HashMap::new() });
        acc.n += 1;
        for i in 0..4 {
            acc.sys[i] += sys[i] as f64;
        }
        for (name, v) in procs {
            if !acc.procs.contains_key(name) {
                acc.procs.insert(name.to_string(), [0.0; 4]);
            }
            if let Some(e) = acc.procs.get_mut(name) {
                for i in 0..4 {
                    e[i] += v[i] as f64;
                }
            }
        }
    }

    pub fn clear(&mut self) {
        self.buckets.clear();
        self.acc = None;
        if let Some(p) = self.path.as_ref().filter(|p| !crate::settings::is_link(p)) {
            let _ = std::fs::remove_file(p);
        }
    }

    fn preview(&self) -> Option<Bucket> {
        self.acc.as_ref().map(|a| finalize(a, &mut |n| Arc::from(n)))
    }

    /// System series over the last `range` seconds, averaged into `npts` slots.
    pub fn series(&self, now: u64, range: u64, npts: usize) -> Vec<Option<V4>> {
        let start = now.saturating_sub(range);
        let mut sums = vec![[0f64; 4]; npts];
        let mut cnt = vec![0u32; npts];
        let prev = self.preview();
        for b in self.buckets.iter().chain(prev.iter()) {
            if b.ts + BUCKET <= start || b.ts > now {
                continue;
            }
            let rel = b.ts.saturating_sub(start) as f64;
            let slot = ((rel / range as f64) * npts as f64) as usize;
            let slot = slot.min(npts - 1);
            for i in 0..4 {
                sums[slot][i] += b.sys[i] as f64;
            }
            cnt[slot] += 1;
        }
        (0..npts)
            .map(|i| {
                if cnt[i] == 0 {
                    None
                } else {
                    let n = cnt[i] as f64;
                    Some([
                        (sums[i][0] / n) as f32,
                        (sums[i][1] / n) as f32,
                        (sums[i][2] / n) as f32,
                        (sums[i][3] / n) as f32,
                    ])
                }
            })
            .collect()
    }

    /// Who used the most of `metric` between `from` and `to` (average per minute). Returns (ranking, minutes with data).
    pub fn ranking(&self, from: u64, to: u64, metric: usize, limit: usize) -> (Vec<(Arc<str>, f32)>, usize) {
        let mut sum: HashMap<Arc<str>, f64> = HashMap::new();
        let mut nb = 0usize;
        let prev = self.preview();
        for b in self.buckets.iter().chain(prev.iter()) {
            if b.ts + BUCKET <= from || b.ts >= to {
                continue;
            }
            nb += 1;
            for (n, v) in &b.top {
                *sum.entry(n.clone()).or_insert(0.0) += v[metric] as f64;
            }
        }
        let mut v: Vec<(Arc<str>, f32)> =
            sum.into_iter().map(|(k, s)| (k, (s / nb.max(1) as f64) as f32)).filter(|(_, x)| *x > 0.0).collect();
        v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));
        v.truncate(limit);
        (v, nb)
    }
}
