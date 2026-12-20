//! Hold what nesting graphs costs, in instructions counted by Valgrind's callgrind.
//!
//! Timing is too noisy on shared CI runners, so each check counts the instructions two
//! functions of one ignored test (`counted`) execute, and compares them:
//!
//! - `nesting_cost`: the same ticks on 1000 sources and sinks written flat and nested one
//!   pair to a graph. Nested may cost at most 2% more (owner, 2026-12-18: "Gate at 2% now").
//! - `load_cost`: loading a chain of graph types 250 deep and one 500 deep. Twice the depth
//!   may cost at most 2.7 times as much (2.3 today): the ids spell their paths, so the work
//!   grows with their length too (owner, 2026-12-18: "Accept, keep path names"). Before
//!   rasl-5u93 it was 5.0 with the builder walking upstream per edge, and 3.1 with the
//!   connect lines rescanned per level.
//!
//! The hashing seeds change from run to run, which moves a count by a few tenths of a
//! percent, so each check sums its counts over [`RUNS`] runs.
//!
//! `cargo xtask cost`, with valgrind installed. Exits 1 when a check fails, 2 when it cannot
//! count.

use std::collections::BTreeMap;
use std::fmt;
use std::process::{Command, ExitCode, Stdio};

use regex::Regex;
use serde_json::Value;

/// One check: the test target, its counted function, its base function, the most counted /
/// base may be, and what that holds.
struct Check {
    target: &'static str,
    counted: &'static str,
    base: &'static str,
    limit: f64,
    holds: &'static str,
}

const CHECKS: [Check; 2] = [
    Check {
        target: "nesting_cost",
        counted: "nested_ticks",
        base: "flat_ticks",
        limit: 1.02,
        holds: "nesting adds at most 2% to a tick",
    },
    Check {
        target: "load_cost",
        counted: "load_deeper",
        base: "load_deep",
        limit: 2.7,
        holds: "twice the depth loads in at most 2.7x",
    },
];

/// Runs per check, their counts summed.
const RUNS: usize = 3;

/// A build, run or annotation that failed: the check cannot count (exit 2).
#[derive(Debug)]
struct CannotCount(String);

impl fmt::Display for CannotCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Run every check: exit 0 when all hold, 1 when one fails, 2 when one cannot count.
pub fn main() -> ExitCode {
    match check() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("cannot count: {error}");
            ExitCode::from(2)
        }
    }
}

/// Run `command` in the repository root, returning its standard output.
fn run(command: &mut Command) -> Result<String, CannotCount> {
    let shown = format!("{command:?}");
    let output = command
        .current_dir(crate::root())
        .stdout(Stdio::piped())
        .output()
        .map_err(|e| CannotCount(format!("{shown}: {e}")))?;
    if !output.status.success() {
        return Err(CannotCount(format!("{shown}: {}", output.status)));
    }
    String::from_utf8(output.stdout).map_err(|e| CannotCount(format!("{shown}: {e}")))
}

/// Build the test targets in release and return each one's executable.
fn test_binaries(targets: &[&str]) -> Result<BTreeMap<String, String>, CannotCount> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut command = Command::new(cargo);
    command.args([
        "test",
        "--release",
        "--locked",
        "-p",
        "rasl-app",
        "--no-run",
    ]);
    for target in targets {
        command.args(["--test", target]);
    }
    command.arg("--message-format=json");
    let built = run(&mut command)?;
    let mut found = BTreeMap::new();
    for line in built.lines() {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let name = message["target"]["name"].as_str().unwrap_or_default();
        if let Some(executable) = message["executable"].as_str() {
            if targets.contains(&name) {
                found.insert(name.to_string(), executable.to_string());
            }
        }
    }
    Ok(found)
}

/// Run the binary's `counted` test under callgrind, collecting only inside `names`, and
/// return each one's inclusive instruction count.
fn counts(binary: &str, names: &[&str]) -> Result<BTreeMap<String, u64>, CannotCount> {
    let out = std::env::temp_dir().join(format!("rasl-callgrind-{}.out", std::process::id()));
    let mut command = Command::new("valgrind");
    command.args([
        "--tool=callgrind",
        &format!("--callgrind-out-file={}", out.display()),
    ]);
    for name in names {
        command.arg(format!("--toggle-collect=*::{name}"));
    }
    command
        .args([
            binary,
            "--ignored",
            "--exact",
            "counted",
            "--test-threads=1",
        ])
        .stderr(Stdio::null());
    run(&mut command)?;
    let annotated = run(Command::new("callgrind_annotate")
        .arg("--inclusive=yes")
        .arg(&out));
    let _ = std::fs::remove_file(&out);
    let annotated = annotated?;
    let mut found = BTreeMap::new();
    for name in names {
        let pattern = Regex::new(&format!(
            r"(?m)^\s*([\d,]+) \(.*::{}(?:\s|$)",
            regex::escape(name)
        ))
        .expect("a valid pattern");
        if let Some(captures) = pattern.captures(&annotated) {
            let count = captures[1].replace(',', "").parse().expect("digits");
            found.insert(name.to_string(), count);
        }
    }
    Ok(found)
}

/// Run every check; false when one fails.
fn check() -> Result<bool, CannotCount> {
    let targets: Vec<&str> = CHECKS.iter().map(|c| c.target).collect();
    let binaries = test_binaries(&targets)?;
    let mut passed = true;
    for check in &CHECKS {
        let binary = binaries
            .get(check.target)
            .ok_or_else(|| CannotCount(format!("{}: no test binary built", check.target)))?;
        let (mut counted, mut base) = (0u64, 0u64);
        for _ in 0..RUNS {
            let once = counts(binary, &[check.counted, check.base])?;
            match (once.get(check.counted), once.get(check.base)) {
                (Some(c), Some(b)) => {
                    counted += c;
                    base += b;
                }
                _ => {
                    return Err(CannotCount(format!(
                        "{}: callgrind counted {:?}, not {} and {}",
                        check.target,
                        once.keys().collect::<Vec<_>>(),
                        check.counted,
                        check.base
                    )))
                }
            }
        }
        let ratio = counted as f64 / base as f64;
        let verdict = if ratio <= check.limit { "ok" } else { "FAILED" };
        println!(
            "{}: {} {} / {} {} = {ratio:.4} (limit {}: {}) {verdict}",
            check.target,
            check.counted,
            thousands(counted),
            check.base,
            thousands(base),
            check.limit,
            check.holds
        );
        passed &= ratio <= check.limit;
    }
    Ok(passed)
}

/// `n` with a comma between each group of three digits.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::thousands;

    #[test]
    fn thousands_groups_by_three() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1234567), "1,234,567");
    }
}
