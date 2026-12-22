//! borestat: watch the burst scores of the BORE scheduler.

mod model;
mod source;
mod tui;

use std::process::exit;

const USAGE: &str = "Usage: borestat [options]
  -n, --nice              plot the effective nice, nice plus burst score (default)
  -s, --score             plot the burst score
  -b, --bars              start with bars instead of the landscape
  -i, --interval SECONDS  time between rows of history, 0.02 to 10 (default: 0.2)
  -l, --live SECONDS      time between updates of the newest line, 0.02 to 10
                          (default: 0.2, needs /proc/bore)
  -h, --help              show this help";

pub fn fail(text: &str) -> ! {
    eprintln!("borestat: {text}");
    exit(1)
}

fn main() {
    let (mut axis, mut bars, mut interval, mut live) = (model::Axis::Nice, false, 0.2f64, 0.2f64);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-n" | "--nice" => axis = model::Axis::Nice,
            "-s" | "--score" => axis = model::Axis::Score,
            "-b" | "--bars" => bars = true,
            "-i" | "--interval" => {
                interval = args.next().and_then(|v| v.parse().ok()).filter(|v| (0.02..=10.0).contains(v))
                    .unwrap_or_else(|| fail("the interval must be 0.02 to 10 seconds"))
            }
            "-l" | "--live" => {
                live = args.next().and_then(|v| v.parse().ok()).filter(|v| (0.02..=10.0).contains(v))
                    .unwrap_or_else(|| fail("the live interval must be 0.02 to 10 seconds"))
            }
            "-h" | "--help" => return println!("{USAGE}"),
            other => fail(&format!("unknown option {other}\n{USAGE}")),
        }
    }
    if !source::is_test() && unsafe { libc::geteuid() } != 0 {
        fail("root privilege required");
    }
    let source = source::Source::open().unwrap_or_else(|text| fail(text));
    if unsafe { libc::isatty(0) == 0 || libc::isatty(1) == 0 } {
        fail("needs a terminal");
    }
    if let Err(error) = tui::Terminal::new(source, axis, interval, live, bars).run() {
        fail(&error.to_string());
    }
}
