//! One sample is a histogram for the picture.  The figures next to it are
//! averages over a second, so that they can be read.

use crate::source::{parse_bore, parse_debug, Settings, Snapshot, Task};
use std::collections::HashMap;
use std::time::Instant;

/// What the tasks are sorted by.
#[derive(Clone, Copy, PartialEq)]
pub enum Axis {
    /// nice plus burst score: the priority the scheduler works with
    Nice,
    Score,
}

pub struct Scale {
    pub first: i32,
    pub steps: usize,
    pub ticks: &'static [i32],
    pub bands: [(i32, &'static str); 5],
    pub name: &'static str,
}

const NICE: Scale = Scale {
    first: -20,
    steps: 47,
    ticks: &[-20, -10, 0, 10, 19, 26],
    bands: [(-20, "<0"), (0, "0"), (1, "1-9"), (10, "10-19"), (20, "20+")],
    name: "effective nice",
};
const SCORE: Scale = Scale {
    first: 0,
    steps: 40,
    ticks: &[0, 5, 10, 15, 20, 25, 30, 35, 39],
    bands: [(0, "0"), (1, "1-4"), (5, "5-9"), (10, "10-14"), (15, "15+")],
    name: "burst score",
};

impl Axis {
    pub fn scale(self) -> &'static Scale {
        match self { Axis::Nice => &NICE, Axis::Score => &SCORE }
    }

    pub fn other(self) -> Axis {
        match self { Axis::Nice => Axis::Score, Axis::Score => Axis::Nice }
    }

    pub fn band(self, value: f32) -> usize {
        self.scale().bands.iter().rposition(|b| value.floor() >= b.0 as f32).unwrap_or(0)
    }
}

const SCHED_IDLE_WEIGHT: f32 = 3.0 / 1024.0;
pub const BAND_COLORS: [[u8; 3]; 5] = [[84, 196, 178], [92, 158, 214], [143, 136, 224], [186, 98, 190], [226, 88, 127]];
/// a histogram for each axis
pub type Counts = [[u16; 47]; 2];

#[derive(Clone, Default)]
pub struct Stats {
    pub running: f32,
    pub blocked: f32,
    pub born: Option<f32>,
    pub on: [Spread; 2],
}

/// The figures that depend on the axis.
#[derive(Clone, Default)]
pub struct Spread {
    pub mean: Option<f32>,
    pub max: Option<i32>,
    pub born_at: Option<f32>,
    /// share of the tasks and of the CPU weight in each band
    pub tasks: [f32; 5],
    pub weight: [f32; 5],
}

/// Tasks of one name, or a single task when `pid` is set.
#[derive(Clone)]
pub struct Row {
    pub name: String,
    pub tasks: f32,
    /// position on each axis; SCHED_IDLE tasks have no effective nice
    pub at: [Option<f32>; 2],
    pub burst: Option<u64>,
    pub weight: f32,
    pub nice: (i32, i32),
    pub cpu: u32,
    pub pid: u32,
}

struct Sum {
    seen: u32,
    at: [Mean; 2],
    burst: Option<u64>,
    weight: f32,
    nice: (i32, i32),
}

#[derive(Clone, Copy, Default)]
struct Mean {
    sum: i32,
    count: u32,
}

impl Mean {
    fn add(&mut self, value: i32) {
        self.sum += value;
        self.count += 1;
    }

    fn get(self) -> Option<f32> {
        (self.count > 0).then(|| self.sum as f32 / self.count as f32)
    }
}

#[derive(Default)]
struct Gather {
    at: Mean,
    max: Option<i32>,
    born_at: Mean,
    tasks: [u32; 5],
    weight: [f32; 5],
}

#[derive(Default)]
struct Window {
    samples: u32,
    running: u32,
    blocked: u32,
    born: u32,
    on: [Gather; 2],
    names: HashMap<Box<[u8]>, Sum>,
}

pub struct Model {
    pub axis: Axis,
    pub settings: Settings,
    pub stats: Option<Stats>,
    pub groups: Vec<Row>,
    pub tasks: Vec<Row>,
    weights: [f32; 47],
    window: Window,
    since: Option<Instant>,
    pids: Vec<u32>,
    before: Vec<u32>,
    primed: bool,
    own: u32,
}

pub fn text(name: &[u8]) -> String {
    name.iter().map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '?' }).collect()
}

impl Model {
    pub fn new(axis: Axis) -> Model {
        Model {
            axis,
            settings: Settings::default(),
            stats: None,
            groups: Vec::new(),
            tasks: Vec::new(),
            weights: std::array::from_fn(|i| 1.25f32.powi(20 - i as i32)),
            window: Window::default(),
            since: None,
            pids: Vec::new(),
            before: Vec::new(),
            primed: false,
            own: std::process::id(),
        }
    }

    pub fn sample(&mut self, file: Snapshot) -> Counts {
        let now = Instant::now();
        let close = self.since.map_or(true, |t| (now - t).as_secs_f32() >= 1.0);
        let mut counts = [[0; 47]; 2];
        std::mem::swap(&mut self.pids, &mut self.before);
        self.pids.clear();
        if close {
            self.tasks.clear();
        }
        self.window.samples += 1;
        let off = self.settings.enabled == Some(0);
        let limit = nice_limit(&self.settings.version);
        let each = |t: Task| {
            if self.own == t.pid {
                return;
            }
            self.pids.push(t.pid);
            let score = t.score as i32;
            let nice = if off { t.nice } else { (t.nice + score).min(limit) };
            let at = [(!t.idle).then_some(nice), Some(score)];
            if self.primed && self.before.binary_search(&t.pid).is_err() {
                self.window.born += 1;
                for (on, value) in self.window.on.iter_mut().zip(at) {
                    value.map(|v| on.born_at.add(v));
                }
            }
            let (running, blocked) = (t.state == b'R', t.state == b'D');
            if !running && !blocked {
                return;
            }
            let w = &mut self.window;
            let weight = at[0].map_or(SCHED_IDLE_WEIGHT, |n| self.weights[(n + 20).clamp(0, 46) as usize]);
            w.running += running as u32;
            w.blocked += blocked as u32;
            for (i, axis) in [Axis::Nice, Axis::Score].into_iter().enumerate() {
                let Some(value) = at[i] else { continue };
                let (on, scale, band) = (&mut w.on[i], axis.scale(), axis.band(value as f32));
                counts[i][(value - scale.first).clamp(0, scale.steps as i32 - 1) as usize] += 1;
                on.at.add(value);
                on.max = on.max.max(Some(value));
                on.tasks[band] += 1;
                on.weight[band] += weight;
            }
            if !w.names.contains_key(t.name) {
                w.names.insert(t.name.into(), Sum { seen: 0, at: Default::default(), burst: None, weight: 0.0, nice: (t.nice, t.nice) });
            }
            let sum = w.names.get_mut(t.name).unwrap();
            sum.seen += 1;
            for (mean, value) in sum.at.iter_mut().zip(at) {
                value.map(|v| mean.add(v));
            }
            sum.burst = sum.burst.max(t.burst);
            sum.weight += weight;
            sum.nice = (sum.nice.0.min(t.nice), sum.nice.1.max(t.nice));
            if close {
                self.tasks.push(Row {
                    name: text(t.name), tasks: 1.0, at: at.map(|v| v.map(|v| v as f32)), burst: t.burst, weight,
                    nice: (t.nice, t.nice), cpu: t.cpu, pid: t.pid,
                });
            }
        };
        let mut settings = if file.debug { parse_debug(file.text, each) } else { parse_bore(file.text, each) };
        if settings.version.is_empty() {
            settings.version = file.version.into();
        }
        self.settings = settings;
        self.pids.sort_unstable();
        self.primed = true;
        if close {
            self.summarize(self.since.map(|t| (now - t).as_secs_f32()));
            self.since = Some(now);
        }
        counts
    }

    fn summarize(&mut self, elapsed: Option<f32>) {
        let w = std::mem::take(&mut self.window);
        let n = w.samples as f32;
        self.stats = Some(Stats {
            running: w.running as f32 / n,
            blocked: w.blocked as f32 / n,
            born: elapsed.map(|t| w.born as f32 / t),
            on: w.on.map(|on| {
                let weight: f32 = on.weight.iter().sum();
                Spread {
                    mean: on.at.get(),
                    max: on.max,
                    born_at: on.born_at.get(),
                    tasks: on.tasks.map(|v| v as f32 / on.at.count.max(1) as f32),
                    weight: on.weight.map(|v| if weight > 0.0 { v / weight } else { 0.0 }),
                }
            }),
        });
        self.groups = w.names.into_iter().map(|(name, s)| Row {
            name: text(&name),
            tasks: s.seen as f32 / n,
            at: s.at.map(Mean::get),
            burst: s.burst,
            weight: s.weight / s.seen as f32,
            nice: s.nice,
            cpu: 0,
            pid: 0,
        }).collect();
        self.sort();
    }

    pub fn show(&mut self, axis: Axis) {
        self.axis = axis;
        self.sort();
    }

    fn sort(&mut self) {
        let at = |row: &Row| row.at[self.axis as usize].unwrap_or(f32::INFINITY);
        self.groups.sort_by(|a, b| at(b).total_cmp(&at(a)).then(b.tasks.total_cmp(&a.tasks)).then(a.name.cmp(&b.name)));
        self.tasks.sort_by(|a, b| at(b).total_cmp(&at(a)).then(b.burst.cmp(&a.burst)).then(a.pid.cmp(&b.pid)));
    }
}

/// BORE 7.0.5 extended the weights from nice 19 to 26.
fn nice_limit(version: &str) -> i32 {
    let mut parts = version.split(['.', '-']).map(|v| v.parse().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0u32);
    if !version.is_empty() && (next(), next(), next()) < (7, 0, 5) { 19 } else { 26 }
}

fn short(value: f64) -> String {
    if value < 9.95 { format!("{value:.1}") } else { format!("{value:.0}") }
}

/// "3.4", "ms" and the like
pub fn time(ns: Option<u64>) -> (String, &'static str) {
    let Some(ns) = ns else { return ("-".into(), "") };
    let ns = ns as f64;
    let (value, unit) = match ns {
        v if v < 9.995e5 => (v / 1e3, "us"),
        v if v < 9.995e8 => (v / 1e6, "ms"),
        v if v < 9.995e11 => (v / 1e9, "s"),
        v => (v / 6e10, "m"),
    };
    (short(value), unit)
}

pub fn percent(ratio: f32) -> String {
    short(ratio as f64 * 100.0) + "%"
}

pub fn count(value: Option<f32>) -> String {
    match value {
        None => "-".into(),
        Some(v) if v < 0.05 => "0".into(),
        Some(v) => short(v as f64),
    }
}

pub fn score(value: Option<f32>) -> String {
    value.map_or("-".into(), |v| format!("{v:.1}"))
}

pub fn nice(range: (i32, i32)) -> String {
    if range.0 == range.1 { range.0.to_string() } else { format!("{}..{}", range.0, range.1) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(version: &str, enabled: u8) -> (Counts, Model) {
        let text = format!("# bore {version} enabled={enabled} offset=24 scale=1536 smoothness=1\n\
            pid cpu state policy nice score burst_ns prev comm\n\
            7 0 R 0 -5 12 1 0 a\n8 0 R 0 19 20 1 0 b\n9 0 R 5 0 3 1 0 c\n10 0 D 3 -20 0 1 0 d\n11 0 S 0 0 0 1 0 e\n");
        let mut model = Model::new(Axis::Nice);
        model.sample(Snapshot { text: text.as_bytes(), debug: false, version: "" });
        let counts = model.sample(Snapshot { text: text.as_bytes(), debug: false, version: "" });
        (counts, model)
    }

    fn places(counts: &[u16], first: i32) -> Vec<i32> {
        (0..).zip(counts).filter(|c| *c.1 > 0).map(|c| c.0 + first).collect()
    }

    #[test]
    fn both_axes() {
        let (counts, model) = sample("7.1.0", 1);
        assert_eq!(places(&counts[0], -20), [-20, 7, 26]);
        assert_eq!(places(&counts[1], 0), [0, 3, 12, 20]);
        let stats = model.stats.unwrap();
        assert_eq!((stats.running, stats.blocked), (3.0, 1.0));
        assert_eq!((stats.on[0].max, stats.on[1].max), (Some(26), Some(20)));
        assert_eq!(model.groups.iter().map(|g| g.name.as_str()).collect::<String>(), "cbad");
        assert_eq!(model.groups[0].at[0], None);
    }

    #[test]
    fn old_kernels_stop_at_19() {
        assert_eq!(places(&sample("7.0.4", 1).0[0], -20), [-20, 7, 19]);
        assert_eq!(["", "7.0.4", "6.6.3", "7.0.5", "7.0.6-rc1", "7.1.0"].map(nice_limit), [26, 19, 19, 26, 26, 26]);
    }

    #[test]
    fn plain_nice_while_bore_is_off() {
        assert_eq!(places(&sample("7.1.0", 0).0[0], -20), [-20, -5, 19]);
    }
}
