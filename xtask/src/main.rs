//! The repository's own tasks, run as `cargo xtask <task>` from anywhere in the repository
//! (the alias is in `.cargo/config.toml`):
//!
//! - `cost`: hold what nesting graphs costs, in instructions counted by Valgrind ([`cost`]).
//! - `lifx-products <products.json> <date fetched>`: write rasl-devices' LIFX products table
//!   ([`lifx`]).
//! - `logo`: draw the logo SVGs in `docs/assets/` ([`logo`]).

mod cost;
mod lifx;
mod logo;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: cargo xtask <task>

tasks:
    cost                                    hold what nesting graphs costs (needs valgrind)
    lifx-products <products.json> <date>    write crates/rasl-devices/src/lifx/products.rs
    logo                                    draw docs/assets/logo.svg, logo-dark.svg and icon.svg";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["cost"] => return cost::main(),
        ["lifx-products", json, date] => lifx::main(json.as_ref(), date),
        ["logo"] => logo::main(),
        ["-h" | "--help" | "help"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The repository's root: the workspace this crate is a member of.
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask/ is in the repository root")
        .to_path_buf()
}
