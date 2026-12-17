//! `rasl-parity GOLDEN CANDIDATE [--limit N]`: compare a candidate trace with a golden one.
//!
//! `rasl-parity trace CONFIG [--ticks N] [--record-every N] [-o OUT]`: record the Rust
//! runtime's trace of a config (300 ticks, every tick by default), to stdout or `OUT` (see
//! `rasl_parity::tracer`). Give `CONFIG` as Python's tracer was given it (relative to the
//! repository root, run from there): the header names it as given.
//!
//! Prints `MATCH` and the counts, or `DIVERGED at` the first divergence (tick, node, port,
//! index, both values) and up to `N - 1` more. Exits 0 on a match, 1 on a divergence, 2 on
//! a usage or read error.

use std::process::ExitCode;

use rasl_parity::{compare, Tolerance, Trace};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("trace") {
        return trace(&args[1..]);
    }
    let mut paths = Vec::new();
    let mut limit = 10usize;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--limit" => match it.next().and_then(|n| n.parse().ok()) {
                Some(n) => limit = n,
                None => return usage("--limit takes a number"),
            },
            "-h" | "--help" => return usage(""),
            _ => paths.push(a.clone()),
        }
    }
    let [golden, candidate] = paths.as_slice() else {
        return usage("give a golden trace and a candidate trace");
    };
    let read = |p: &str| Trace::read_path(p).map_err(|e| format!("{p}: {e}"));
    let (golden, candidate) = match (read(golden), read(candidate)) {
        (Ok(g), Ok(c)) => (g, c),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("rasl-parity: {e}");
            return ExitCode::from(2);
        }
    };
    let report = compare(&golden, &candidate, &Tolerance::default(), limit);
    println!("{report}");
    if report.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn trace(args: &[String]) -> ExitCode {
    let mut config = None;
    let mut ticks = 300i64;
    let mut record_every = 1i64;
    let mut out_path = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--ticks" => match it.next().and_then(|n| n.parse().ok()) {
                Some(n) => ticks = n,
                None => return usage("--ticks takes a number"),
            },
            "--record-every" => match it.next().and_then(|n| n.parse().ok()) {
                Some(n) if n > 0 => record_every = n,
                _ => return usage("--record-every takes a positive number"),
            },
            "-o" | "--out" => match it.next() {
                Some(p) => out_path = Some(p.clone()),
                None => return usage("-o takes a path"),
            },
            _ if config.is_none() => config = Some(a.clone()),
            _ => return usage("trace takes one config"),
        }
    }
    let Some(config) = config else {
        return usage("give a config to trace");
    };
    let run = rasl_parity::tracer::Run {
        config: std::path::Path::new(&config),
        label: &config,
        ticks,
        record_every,
    };
    let result = (|| -> Result<(), rasl_parity::tracer::TracerError> {
        let out: Box<dyn std::io::Write> = match &out_path {
            Some(p) => Box::new(std::io::BufWriter::new(std::fs::File::create(p)?)),
            None => Box::new(std::io::BufWriter::new(std::io::stdout().lock())),
        };
        let mut out = rasl_parity::tracer::trace(&run, out)?;
        out.flush()?;
        Ok(())
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rasl-parity: {config}: {e}");
            ExitCode::from(2)
        }
    }
}

fn usage(problem: &str) -> ExitCode {
    if !problem.is_empty() {
        eprintln!("rasl-parity: {problem}");
    }
    eprintln!("usage: rasl-parity GOLDEN CANDIDATE [--limit N]");
    eprintln!("       rasl-parity trace CONFIG [--ticks N] [--record-every N] [-o OUT]");
    ExitCode::from(2)
}
