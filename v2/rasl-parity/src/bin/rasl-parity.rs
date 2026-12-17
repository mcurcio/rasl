//! `rasl-parity GOLDEN CANDIDATE [--limit N]`: compare a candidate trace with a golden one.
//!
//! Prints `MATCH` and the counts, or `DIVERGED at` the first divergence (tick, node, port,
//! index, both values) and up to `N - 1` more. Exits 0 on a match, 1 on a divergence, 2 on
//! a usage or read error.

use std::process::ExitCode;

use rasl_parity::{compare, Tolerance, Trace};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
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

fn usage(problem: &str) -> ExitCode {
    if !problem.is_empty() {
        eprintln!("rasl-parity: {problem}");
    }
    eprintln!("usage: rasl-parity GOLDEN CANDIDATE [--limit N]");
    ExitCode::from(2)
}
