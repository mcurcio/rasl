//! The `rasl-healthcheck` binary (see [`rasl_app::healthcheck`]).

fn main() {
    std::process::exit(rasl_app::healthcheck::main(std::env::var_os(
        rasl_app::healthcheck::PORT_ENV,
    )));
}
