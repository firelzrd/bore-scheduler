//! The terminal view.

use crate::model::{self, Axis, Counts, Model, Row, BAND_COLORS};
use crate::source::Source;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::{Result, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SIGMA: f32 = 0.55;
const EDGE: f32 = 2.5;
const ROW_DY: usize = 3;
const RELIEF: usize = 24;
const MIN_SCALE: f32 = 8.0;
const PALETTE: [[f32; 3]; 5] = [[100., 138., 190.], [120., 158., 204.], [148., 184., 220.], [176., 202., 226.], [240., 246., 252.]];
const DOT_BITS: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];
const PANEL: usize = 61;
const DIM: [u8; 3] = [140, 146, 158];
const HELP: &str = "\
Landscape
  left to right   effective nice, -20 to 26, or burst score, 0 to 39 (key n)
  front to back   now to the past
  height          runnable and blocked tasks there (log scale)
  Effective nice (E.NICE) is nice plus burst score. BORE goes up to 26.

Figures, averaged over a second
  RUNNING   running or ready to run
  BLOCKED   waiting inside the kernel (state D)
  BORN      new tasks and where they started; the shortest-lived are missed

Bands
  TASKS     how the running and blocked tasks spread
  WEIGHT    how the CPU weight spreads (cgroups are not considered)

Table
  WEIGHT    100% is a task at E.NICE 0

Any key closes this";

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}

/// Raw mode and the second screen, undone when dropped.
struct Screen(libc::termios);

impl Screen {
    fn open() -> Result<Screen> {
        unsafe {
            let mut old: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut old) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut raw = old;
            raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
            raw.c_cc[libc::VMIN] = 0;
            raw.c_cc[libc::VTIME] = 0;
            libc::tcsetattr(0, libc::TCSANOW, &raw);
            for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
                libc::signal(signal, on_signal as extern "C" fn(i32) as libc::sighandler_t);
            }
            print!("\x1b[?1049h\x1b[?25l");
            Ok(Screen(old))
        }
    }

    fn size() -> (usize, usize) {
        unsafe {
            let mut w: libc::winsize = std::mem::zeroed();
            libc::ioctl(1, libc::TIOCGWINSZ, &mut w);
            if w.ws_row == 0 || w.ws_col == 0 { (24, 80) } else { (w.ws_row as usize, w.ws_col as usize) }
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = write!(std::io::stdout(), "\x1b[0m\x1b[?25h\x1b[?1049l").and_then(|_| std::io::stdout().flush());
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Panel {
    Groups,
    Tasks,
    Hidden,
}

struct Slice {
    counts: Counts,
    curve: Vec<f32>,
}

#[derive(Default)]
struct Layout {
    size: (usize, usize),
    wide: bool,
    full: bool,
    cols: usize,
    rows: usize,
    width: usize,
    height: usize,
    span: usize,
    relief: f32,
    depth: usize,
    slant: f32,
    kernel: Vec<Vec<(usize, f32)>>,
}

pub struct Terminal {
    source: Source,
    model: Model,
    interval: f64,
    live: f64,
    /// samples taken for the front line since it was started
    taken: u32,
    bars: bool,
    panel: Panel,
    help: bool,
    paused: bool,
    truecolor: bool,
    history: VecDeque<Slice>,
    scale: f32,
    layout: Layout,
    bits: Vec<u8>,
    colors: Vec<[u8; 3]>,
    horizon: Vec<usize>,
}

impl Terminal {
    pub fn new(source: Source, axis: Axis, interval: f64, live: f64, bars: bool) -> Terminal {
        let truecolor = std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit");
        Terminal {
            source, interval, live, bars, truecolor,
            taken: 0,
            model: Model::new(axis),
            panel: Panel::Groups,
            help: false,
            paused: false,
            history: VecDeque::new(),
            scale: MIN_SCALE,
            layout: Layout::default(),
            bits: Vec::new(),
            colors: Vec::new(),
            horizon: Vec::new(),
        }
    }

    pub fn run(&mut self) -> Result<()> {
        let _screen = Screen::open()?;
        let mut due = Instant::now();
        while !STOP.load(Ordering::Relaxed) {
            if !self.paused && Instant::now() >= due {
                let steps = self.steps();
                due = (due + Duration::from_secs_f64(self.interval / steps as f64)).max(Instant::now());
                let counts = self.model.sample(self.source.read()?);
                let slice = Slice { counts, curve: Vec::new() };
                match self.history.front_mut() {
                    Some(front) if self.taken < steps => *front = slice,
                    _ => {
                        self.history.push_front(slice);
                        self.taken = 0;
                    }
                }
                self.taken += 1;
                let target = self.peak().max(MIN_SCALE);
                self.scale += (target - self.scale) * (1.0 - 0.75f32.powf(1.0 / steps as f32));
            }
            let frame = self.render();
            let mut out = std::io::stdout().lock();
            out.write_all(frame.as_bytes())?;
            out.flush()?;
            drop(out);
            let wait = if self.paused { 1000 } else {
                (due.saturating_duration_since(Instant::now()).as_micros() as i32 + 999) / 1000
            };
            let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut fd, 1, wait) } > 0 {
                let mut keys = [0u8; 16];
                let n = unsafe { libc::read(0, keys.as_mut_ptr().cast(), keys.len()) };
                if n <= 0 || self.key(&keys[..n as usize]) {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Samples per row of history: the front line is redrawn this many times
    /// before it moves back.  The debug file is too costly to read that often.
    fn steps(&self) -> u32 {
        steps(self.interval, self.live, self.source.debug)
    }

    /// true to quit
    fn key(&mut self, input: &[u8]) -> bool {
        if input == [3] {
            return true;
        }
        if self.help {
            self.help = false;
            return false;
        }
        match input {
            b"q" | b"\x1b" => return true,
            b" " => self.paused = !self.paused,
            b"v" => self.bars = !self.bars,
            b"n" => {
                self.model.show(self.model.axis.other());
                self.layout.size = (0, 0);
            }
            b"t" => {
                self.panel = match self.panel {
                    Panel::Groups => Panel::Tasks,
                    Panel::Tasks => Panel::Hidden,
                    Panel::Hidden => Panel::Groups,
                };
                self.layout.size = (0, 0);
            }
            b"+" | b"=" => self.interval = (self.interval / 2.0).max(0.05),
            b"-" => self.interval = (self.interval * 2.0).min(3.2),
            b"?" | b"h" => self.help = true,
            _ => {}
        }
        false
    }

    fn resize(&mut self) -> bool {
        let size = Screen::size();
        if size == self.layout.size {
            return false;
        }
        let (lines, columns) = size;
        let wide = self.panel != Panel::Hidden && columns >= 80 + PANEL;
        let full = lines >= 22;
        let cols = (if wide { columns - PANEL - 1 } else { columns }).max(20);
        let rows = lines.saturating_sub(if full { 8 } else { 4 }).max(4);
        let (width, height) = (cols * 2, rows * 4);
        let span = width * 4 / 5;
        let relief = RELIEF.min(height * 9 / 20);
        let depth = ((height - relief).saturating_sub(2) / ROW_DY + 1).max(2);
        let steps = self.model.axis.scale().steps as f32;
        let kernel = (0..span).map(|x| {
            let pos = x as f32 * (steps - 1.0 + 2.0 * EDGE) / (span - 1) as f32 - EDGE;
            let (from, to) = ((pos - EDGE).ceil().max(0.0), (pos + EDGE).floor().min(steps - 1.0));
            (from as usize..=to as usize).map(|s| (s, (-((pos - s as f32) / SIGMA).powi(2) / 2.0).exp())).collect()
        }).collect();
        self.layout = Layout {
            size, wide, full, cols, rows, width, height, span, relief: relief as f32, depth,
            slant: (width - span - 1) as f32 / (depth - 1) as f32, kernel,
        };
        self.history.iter_mut().for_each(|s| s.curve.clear());
        true
    }

    fn peak(&mut self) -> f32 {
        let (kernel, axis) = (&self.layout.kernel, self.model.axis as usize);
        self.history.iter_mut().map(|slice| {
            if slice.curve.is_empty() {
                slice.curve = kernel.iter().map(|weights| {
                    (1.0 + weights.iter().map(|&(s, w)| w * slice.counts[axis][s] as f32).sum::<f32>()).log2()
                }).collect();
            }
            slice.curve.iter().fold(0.0, |a: f32, &b| a.max(b))
        }).fold(0.0, f32::max)
    }

    fn render(&mut self) -> String {
        let mut out = String::with_capacity(48 * 1024);
        out.push_str("\x1b[?2026h\x1b[H");
        if self.resize() {
            out.push_str("\x1b[2J");
            self.peak();
        }
        self.history.truncate(self.layout.depth.max(6));
        let (lines, height) = (self.layout.size.0, self.layout.rows + 2);
        let mut rows = vec![self.title(), self.figures()];
        if self.layout.full {
            rows.push(self.band("TASKS ", |s| &s.tasks));
            rows.push(self.band("WEIGHT", |s| &s.weight));
            rows.push(String::new());
        }
        let mut body = if self.help { self.help_rows(height) } else if self.bars { self.bar_rows(height) } else { self.landscape() };
        body.resize(height, String::new());
        rows.append(&mut body);
        let hint = " q quit   space pause   n nice/score   v view   t table   -/+ speed   ? help";
        rows.push(self.ink(DIM) + &hint[..hint.len().min(self.layout.cols - 1)]);
        let side = if self.layout.wide { self.table(rows.len() - 3) } else { Vec::new() };
        let shown = rows.len().min(lines);
        for (i, row) in rows.iter().take(shown).enumerate() {
            let _ = write!(out, "\x1b[0m{row}\x1b[0m\x1b[K");
            if let Some(text) = i.checked_sub(2).and_then(|i| side.get(i)) {
                let _ = write!(out, "\x1b[{};{}H{text}\x1b[0m\x1b[K", i + 1, self.layout.cols + 2);
            }
            if i + 1 < shown {
                out.push_str("\r\n");
            }
        }
        out.push_str("\x1b[0m\x1b[J\x1b[?2026l");
        out
    }

    /// Fields of fixed width; one that does not fit is left out, never cut.
    fn fields(&self, list: Vec<Vec<(String, String)>>) -> String {
        let mut room = self.layout.size.1 - 1;
        let mut out = String::new();
        for parts in list {
            let width: usize = parts.iter().map(|p| p.0.len()).sum();
            if width > room {
                continue;
            }
            room -= width;
            for (text, style) in parts {
                let _ = write!(out, "\x1b[0m{style}{text}");
            }
        }
        out
    }

    fn title(&self) -> String {
        let s = &self.model.settings;
        let (dim, bold) = (self.ink(DIM), "\x1b[1m".to_string());
        let (state, color) = match (s.enabled, self.paused) {
            (Some(0), _) => ("OFF", [250, 205, 70]),
            (_, true) => ("PAUSED", [250, 205, 70]),
            _ => ("on", BAND_COLORS[0]),
        };
        let span = |ns| { let (v, u) = model::time(Some(ns)); format!("{v}{u}") };
        let mut list = vec![vec![(format!(" BORE {:<8}", s.version), bold), (format!("{state:<8}"), self.ink(color))]];
        let mut add = |text: String, width: usize| list.push(vec![(format!("{text:<width$}"), dim.clone())]);
        if let Some(v) = s.offset { add(format!("offset {v}"), 12) }
        if let Some(v) = s.scale { add(format!("scale {v}"), 13) }
        add(format!("every {}", span((self.interval * 1e9) as u64)), 12);
        self.fields(list)
    }

    fn figures(&self) -> String {
        let Some(s) = &self.model.stats else { return String::new() };
        let label = |text: &str| (text.to_string(), self.ink(DIM));
        let value = |text: String, width: usize| (format!("{text:>width$}"), "\x1b[1m".to_string());
        let (on, nice) = (&s.on[self.model.axis as usize], self.model.axis == Axis::Nice);
        let list = vec![
            vec![label(" RUNNING"), value(model::count(Some(s.running)), 5)],
            vec![label("  BLOCKED"), value(model::count(Some(s.blocked)), 4)],
            vec![label(if nice { "  E.NICE" } else { "  SCORE" }), value(model::score(on.mean), 6), label(" max"), value(on.max.map_or("-".into(), |v| v.to_string()), 3)],
            vec![label("  BORN"), value(model::count(s.born) + "/s", 7), label(" at"), value(model::score(on.born_at), 5)],
        ];
        self.fields(list)
    }

    fn band(&self, label: &str, values: impl Fn(&model::Spread) -> &[f32; 5]) -> String {
        let mut out = format!(" {}{label}\x1b[0m ", self.ink(DIM));
        let Some(stats) = &self.model.stats else { return String::new() };
        let width = (self.layout.cols - 10).max(10) as f32;
        let (mut sum, mut from) = (0.0, 0);
        for (i, share) in values(&stats.on[self.model.axis as usize]).iter().enumerate() {
            sum += share;
            let to = (sum * width).round() as usize;
            let room = to - from;
            from = to;
            let name = self.model.axis.scale().bands[i].1;
            let text = [format!(" {name}  {:.0}%", share * 100.0), format!(" {name}"), String::new()].into_iter()
                .find(|t| t.len() < room || t.is_empty()).unwrap();
            let _ = write!(out, "{}{text:<room$}", self.paint(BAND_COLORS[i]));
        }
        out
    }

    fn help_rows(&self, height: usize) -> Vec<String> {
        let tight = HELP.lines().count() > height;
        HELP.lines().filter(|l| !tight || !l.is_empty()).take(height)
            .map(|l| format!("  {}", &l[..l.len().min(self.layout.cols - 3)])).collect()
    }

    fn table(&self, height: usize) -> Vec<String> {
        let groups = self.panel == Panel::Groups;
        let list = if groups { &self.model.groups } else { &self.model.tasks };
        let dim = self.ink(DIM);
        let head = if groups { "TASKS" } else { "CPU" };
        let mut rows = vec![format!("{dim}{head:>5}  {:<15} {:>6} {:>6} {:>6}  NAME", if self.model.axis == Axis::Nice { "E.NICE" } else { "SCORE" }, "BURST", "WEIGHT", "NICE")];
        let room = height.saturating_sub(1);
        let shown = if list.len() > room { room.saturating_sub(1) } else { list.len() };
        rows.extend(list[..shown].iter().map(|t| self.table_row(t, groups)));
        if shown < list.len() {
            rows.push(format!("{dim}{:>7}{} more", "", list.len() - shown));
        }
        rows
    }

    fn table_row(&self, t: &Row, groups: bool) -> String {
        let first = if groups { model::count(Some(t.tasks)) } else { t.cpu.to_string() };
        let (burst, unit) = model::time(t.burst);
        let at = t.at[self.model.axis as usize];
        format!("{first:>5}  {}{:>5} {burst:>4}{unit:<2} {:>6} {:>6}  {:.15}",
            self.gauge(at, 10), model::score(at), model::percent(t.weight), model::nice(t.nice), t.name)
    }

    fn gauge(&self, value: Option<f32>, width: usize) -> String {
        let (axis, scale) = (self.model.axis, self.model.axis.scale());
        let last = scale.first + scale.steps as i32 - 1;
        let value = value.unwrap_or(scale.first as f32).clamp(scale.first as f32, last as f32);
        let eighths = ((value - scale.first as f32) * (width * 8) as f32 / (scale.steps - 1) as f32).round() as usize;
        let (bar, used) = blocks(eighths);
        format!("{}{bar}{}{}\x1b[0m", self.ink(BAND_COLORS[axis.band(value)]), self.ink([70, 74, 84]), "·".repeat(width - used))
    }

    fn bar_rows(&self, height: usize) -> Vec<String> {
        // the front line is still moving when it is sampled more than once a row
        let front = usize::from(self.steps() > 1 && self.history.len() > 1);
        let recent = (self.history.len() - front).min(5).max(1);
        let (axis, scale) = (self.model.axis, self.model.axis.scale());
        let mut mean = vec![0.0f32; scale.steps];
        for slice in self.history.iter().skip(front).take(recent) {
            mean.iter_mut().zip(slice.counts[axis as usize]).for_each(|(m, c)| *m += c as f32 / recent as f32);
        }
        let per = scale.steps.div_ceil(height - 1);
        let slots: Vec<f32> = mean.chunks(per).map(|c| c.iter().sum()).collect();
        let peak = slots.iter().fold(1.0f32, |a, &b| a.max(b));
        let dim = self.ink(DIM);
        let mut rows = vec![format!("{dim} {:>8} TASKS", if axis == Axis::Nice { "E.NICE" } else { "SCORE" })];
        rows.extend(slots.iter().enumerate().map(|(i, &n)| {
            let from = scale.first + (i * per) as i32;
            let to = scale.first + ((i + 1) * per).min(scale.steps) as i32 - 1;
            let range = model::nice((from, to));
            let bar = blocks((n * ((self.layout.cols.max(28) - 21) * 8) as f32 / peak).round() as usize).0;
            format!(" {dim}{range:>8}\x1b[0m {:>5}  {}{bar}", model::count(Some(n)), self.ink(BAND_COLORS[axis.band(from as f32)]))
        }));
        rows
    }

    fn landscape(&mut self) -> Vec<String> {
        self.draw();
        let l = &self.layout;
        let dim = self.ink(DIM);
        let mut rows: Vec<String> = (0..l.rows).map(|row| {
            let mut out = String::with_capacity(l.cols * 6);
            let mark = [0, l.depth / 3, l.depth * 2 / 3].into_iter().find(|age| (l.height - 1 - age * ROW_DY) / 4 == row)
                .map(|age| (((age as f32 * l.slant + l.span as f32) / 2.0).ceil() as usize + 1,
                            if age == 0 { "now".into() } else { format!("-{:.1}s", age as f64 * self.interval) }))
                .filter(|(at, text)| at + text.len() < l.cols && self.bits[row * l.cols + at..][..text.len()].iter().all(|&b| b == 0));
            let (mut last, mut col) = (None, 0);
            while col < l.cols {
                if let Some((_, text)) = mark.as_ref().filter(|m| m.0 == col) {
                    let _ = write!(out, "{dim}{text}");
                    last = None;
                    col += text.len();
                    continue;
                }
                let cell = row * l.cols + col;
                if self.bits[cell] == 0 {
                    out.push(' ');
                } else {
                    if last != Some(self.colors[cell]) {
                        last = Some(self.colors[cell]);
                        out.push_str(&self.ink(self.colors[cell]));
                    }
                    out.push(char::from_u32(0x2800 + self.bits[cell] as u32).unwrap());
                }
                col += 1;
            }
            out
        }).collect();
        let scale = self.model.axis.scale();
        for numbers in [false, true] {
            let mut line = vec![b' '; l.cols - 1];
            let mut put = |at: usize, text: &str| {
                if at + text.len() <= line.len() {
                    line[at..at + text.len()].copy_from_slice(text.as_bytes());
                }
            };
            let column = |value: i32| (((value - scale.first) as f32 + EDGE) * (l.span - 1) as f32
                / (scale.steps as f32 - 1.0 + 2.0 * EDGE) / 2.0).round() as usize;
            if self.model.axis == Axis::Nice && !numbers {
                let (from, to) = (column(19), column(26));
                put(from, &"=".repeat(to - from));
            }
            for &value in scale.ticks {
                put(column(value), &if numbers { value.to_string() } else { "|".into() });
            }
            if numbers {
                put(l.span / 2 + 2, scale.name);
            }
            rows.push(dim.clone() + &String::from_utf8(line).unwrap());
        }
        rows
    }

    fn draw(&mut self) {
        let l = &self.layout;
        self.bits.clear();
        self.bits.resize(l.rows * l.cols, 0);
        self.colors.resize(l.rows * l.cols, [0; 3]);
        self.horizon.clear();
        self.horizon.resize(l.width, l.height);
        let dimming = if self.truecolor { 0.65 } else { 0.35 };
        for (age, slice) in self.history.iter().take(l.depth).enumerate() {
            let left = (age as f32 * l.slant).round() as usize;
            let base = (l.height - 1 - age * ROW_DY) as i32;
            let fade = 1.0 - dimming * age as f32 / l.depth as f32;
            let mut prev: Option<i32> = None;
            for (i, value) in slice.curve.iter().enumerate() {
                let x = left + i;
                let y = base - (value / self.scale * l.relief).round() as i32;
                let rise = prev.map_or(0, |p| p - y);
                let from = prev.map_or(y, |p| p - rise.signum());
                let (top, bottom) = (from.min(y), from.max(y).min(self.horizon[x] as i32 - 1));
                let light = fade * (1.0 + (rise as f32 * 0.09).clamp(-0.4, 0.25));
                for dot in top.max(0)..=bottom {
                    let cell = dot as usize / 4 * l.cols + x / 2;
                    if self.bits[cell] == 0 {
                        self.colors[cell] = height_color((base - dot) as f32 / l.relief, light);
                    }
                    self.bits[cell] |= DOT_BITS[x % 2][dot as usize % 4];
                }
                self.horizon[x] = self.horizon[x].min(top.max(0) as usize);
                prev = Some(y);
            }
        }
    }

    fn ink(&self, rgb: [u8; 3]) -> String {
        format!("\x1b[38;{}m", self.code(rgb))
    }

    fn paint(&self, rgb: [u8; 3]) -> String {
        format!("\x1b[38;{};48;{}m", self.code([16, 18, 24]), self.code(rgb))
    }

    fn code(&self, rgb: [u8; 3]) -> String {
        if self.truecolor {
            return format!("2;{};{};{}", rgb[0], rgb[1], rgb[2]);
        }
        let [r, g, b] = rgb.map(|v| match v { 0..=47 => 0, 48..=114 => 1, _ => (v as u32 - 35) / 40 });
        format!("5;{}", 16 + 36 * r + 6 * g + b)
    }
}

fn steps(interval: f64, live: f64, debug: bool) -> u32 {
    if debug { 1 } else { (interval / live).round().max(1.0) as u32 }
}

fn blocks(eighths: usize) -> (String, usize) {
    let mut bar = "█".repeat(eighths / 8);
    if eighths % 8 > 0 {
        bar.push(char::from_u32(0x2590 - (eighths % 8) as u32).unwrap());
    }
    (bar, eighths.div_ceil(8))
}

fn height_color(level: f32, light: f32) -> [u8; 3] {
    let pos = level.clamp(0.0, 1.0) * (PALETTE.len() - 1) as f32;
    let i = (pos as usize).min(PALETTE.len() - 2);
    std::array::from_fn(|c| ((PALETTE[i][c] + (PALETTE[i + 1][c] - PALETTE[i][c]) * (pos - i as f32)) * light) as u8 & 0xfc)
}
