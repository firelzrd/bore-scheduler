//! Reads /proc/bore, or the scheduler's debug file on kernels without it.

use std::fs::File;
use std::io::{Read, Result};

const PROC_BORE: &str = "/proc/bore";
const DEBUG: [&str; 2] = ["/sys/kernel/debug/sched/debug", "/proc/sched_debug"];
const SYSCTL: &str = "/proc/sys/kernel/";

pub fn is_test() -> bool {
    std::env::var_os("BORESTAT_FILE").is_some()
}

pub struct Source {
    path: String,
    pub debug: bool,
    /// from the boot log, for kernels that do not say it in the file
    version: String,
    buffer: Vec<u8>,
}

impl Source {
    pub fn open() -> std::result::Result<Source, &'static str> {
        let exists = |p: &str| std::path::Path::new(p).exists();
        let (path, debug) = if let Ok(path) = std::env::var("BORESTAT_FILE") {
            (path, false)
        } else if !exists("/proc/sys/kernel/sched_bore") {
            return Err("BORE scheduler not found");
        } else if exists(PROC_BORE) {
            (PROC_BORE.into(), false)
        } else if let Some(path) = DEBUG.into_iter().find(|p| exists(p)) {
            (path.into(), true)
        } else {
            return Err("neither /proc/bore nor the sched debug file found; is debugfs mounted?");
        };
        let version = if debug { logged_version().unwrap_or_default() } else { String::new() };
        Ok(Source { path, debug, version, buffer: Vec::new() })
    }

    pub fn read(&mut self) -> Result<Snapshot<'_>> {
        self.buffer.clear();
        File::open(&self.path)?.read_to_end(&mut self.buffer)?;
        Ok(Snapshot { text: &self.buffer, debug: self.debug, version: &self.version })
    }
}

pub struct Snapshot<'a> {
    pub text: &'a [u8],
    pub debug: bool,
    pub version: &'a str,
}

fn logged_version() -> Option<String> {
    const READ_ALL: i32 = 3;
    const SIZE: i32 = 10;
    let size = unsafe { libc::klogctl(SIZE, std::ptr::null_mut(), 0) };
    let mut log = vec![0u8; usize::try_from(size).ok()?];
    let n = unsafe { libc::klogctl(READ_ALL, log.as_mut_ptr().cast(), size) };
    find_version(&String::from_utf8_lossy(log.get(..usize::try_from(n).ok()?)?))
}

fn find_version(log: &str) -> Option<String> {
    let (_, rest) = log.split_once("BORE CPU Scheduler modification ")?;
    rest.split_whitespace().next().map(String::from)
}

#[derive(Clone, Default, PartialEq)]
pub struct Settings {
    pub version: String,
    pub enabled: Option<u64>,
    pub offset: Option<u64>,
    pub scale: Option<u64>,
}

pub struct Task<'a> {
    pub pid: u32,
    pub cpu: u32,
    pub state: u8,
    /// SCHED_IDLE, false where the file does not tell
    pub idle: bool,
    pub nice: i32,
    pub score: u32,
    pub burst: Option<u64>,
    pub name: &'a [u8],
}

fn number<T: std::str::FromStr>(text: &[u8]) -> Option<T> {
    std::str::from_utf8(text).ok()?.parse().ok()
}

/// A "# bore VERSION key=value ..." line, a line of column names, then one
/// task per line with the name in the last column.
pub fn parse_bore<'a>(text: &'a [u8], mut each: impl FnMut(Task<'a>)) -> Settings {
    let mut lines = text.split(|&c| c == b'\n');
    let mut settings = Settings::default();
    for (i, word) in String::from_utf8_lossy(lines.next().unwrap_or(b"")).split(' ').enumerate() {
        match word.split_once('=') {
            Some(("enabled", v)) => settings.enabled = v.parse().ok(),
            Some(("offset", v)) => settings.offset = v.parse().ok(),
            Some(("scale", v)) => settings.scale = v.parse().ok(),
            None if i == 2 => settings.version = word.into(),
            _ => {}
        }
    }
    let names: Vec<&[u8]> = lines.next().unwrap_or(b"").split(|&c| c == b' ').collect();
    let at = |name: &str| names.iter().position(|n| *n == name.as_bytes()).unwrap_or(usize::MAX);
    let (pid, cpu, state) = (at("pid"), at("cpu"), at("state"));
    let policy = at("policy");
    let (nice, score, burst) = (at("nice"), at("score"), at("burst_ns"));
    let mut field: Vec<&[u8]> = Vec::with_capacity(names.len());
    for line in lines.filter(|l| !l.is_empty()) {
        field.clear();
        field.extend(line.splitn(names.len(), |&c| c == b' '));
        let get = |i: usize| field.get(i).copied().unwrap_or(b"");
        let (Some(pid), Some(score)) = (number(get(pid)), number(get(score))) else { continue };
        each(Task {
            pid,
            cpu: number(get(cpu)).unwrap_or(0),
            state: *get(state).first().unwrap_or(&b'?'),
            idle: number(get(policy)) == Some(5u32),
            nice: number(get(nice)).unwrap_or(0),
            score,
            burst: number(get(burst)),
            name: field.last().copied().unwrap_or(b""),
        });
    }
    settings
}

/// The columns of the debug file differ between kernel versions, so find the
/// fields by their shape: switches, prio, 3 or 4 times, score.
pub fn parse_debug<'a>(text: &'a [u8], mut each: impl FnMut(Task<'a>)) -> Settings {
    let mut cpu = 0;
    let whole = |w: &[u8]| number::<i64>(w);
    let times = |w: &&[u8]| w.contains(&b'.') && number::<f64>(w).is_some();
    let mut words: Vec<&[u8]> = Vec::with_capacity(24);
    for line in text.split(|&c| c == b'\n') {
        if let Some(rest) = line.strip_prefix(b"cpu#") {
            cpu = number(rest.split(|&c| c == b',').next().unwrap_or(b"")).unwrap_or(cpu);
        }
        if line.len() <= 18 || line[0] == b' ' && line[1] == b' ' {
            continue;
        }
        words.clear();
        words.extend(line[18..].split(|c| c.is_ascii_whitespace()).filter(|w| !w.is_empty()));
        let Some(pid) = words.first().and_then(|w| number(w)) else { continue };
        let found = (1..words.len()).find_map(|i| {
            whole(words[i])?;
            let prio = whole(words.get(i + 1)?)?;
            let count = words[i + 2..].iter().take_while(|w| times(w)).count();
            let score = whole(words.get(i + 2 + count)?)?;
            (3..=4).contains(&count).then_some((prio, score))
        });
        // lower numbers are real-time and deadline tasks, which BORE leaves alone
        if let Some((prio, score)) = found.filter(|f| (100..140).contains(&f.0)) {
            each(Task {
                pid, cpu, state: line[1], idle: false, nice: prio as i32 - 120, score: score.max(0) as u32,
                burst: None, name: line[3..18].trim_ascii(),
            });
        }
    }
    let sysctl = |name: &str| std::fs::read_to_string(format!("{SYSCTL}{name}")).ok()?.trim().parse().ok();
    Settings {
        version: String::new(),
        enabled: sysctl("sched_bore"),
        offset: sysctl("sched_burst_penalty_offset"),
        scale: sysctl("sched_burst_penalty_scale"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_debug_file() {
        let text = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sched-debug-7.3.txt")).unwrap();
        let mut tasks = Vec::new();
        parse_debug(&text, |t| tasks.push((t.pid, t.cpu, t.state, t.nice, t.score, String::from_utf8_lossy(t.name).into_owned())));
        assert!(tasks.len() > 50, "{} tasks", tasks.len());
        assert!(tasks.iter().filter(|t| t.2 == b'R' && t.4 >= 10 && t.5 == "init").count() >= 3, "{tasks:?}");
        assert!(tasks.iter().any(|t| t.5 == "kthreadd" && t.0 == 2 && t.3 == 0 && t.4 == 0));
        assert!(tasks.iter().any(|t| t.3 == -20));
        assert!(tasks.iter().all(|t| (-20..=19).contains(&t.3)), "{tasks:?}");
        assert!(tasks.iter().any(|t| t.1 > 0));
    }

    #[test]
    fn finds_the_version_in_the_boot_log() {
        let log = "<6>[    0.1] rcu: x\n<6>[    0.2] BORE CPU Scheduler modification 7.0.4 by Masahito Suzuki\n<6>[ 0.3] y";
        assert_eq!(find_version(log).as_deref(), Some("7.0.4"));
        assert_eq!(find_version("nothing"), None);
    }

    #[test]
    fn reads_proc_bore() {
        let text = b"# bore 7.1.0 enabled=1 offset=24 scale=1536 smoothness=1\n\
            pid cpu state policy nice score burst_ns prev comm\n\
            7 3 R 5 -5 12 5000 4 my prog\\012x\n";
        let mut tasks = Vec::new();
        let s = parse_bore(text, |t| tasks.push((t.pid, t.idle, t.nice, t.score, t.burst, t.name.to_vec())));
        assert_eq!((s.version.as_str(), s.offset), ("7.1.0", Some(24)));
        assert_eq!(tasks, [(7, true, -5, 12, Some(5000), b"my prog\\012x".to_vec())]);
    }
}
