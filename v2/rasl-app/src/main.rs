//! The `rasl` binary (see [`rasl_app::cli`]).

fn main() {
    std::process::exit(rasl_app::cli::main(std::env::args_os().skip(1)));
}
