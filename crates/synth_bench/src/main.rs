//! `synth_bench`: self-contained synthetic workload binary for `zen2top` HIL testing.

use std::process::ExitCode;

use synth_bench::{parse_cli_args, workloads::execute};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match parse_cli_args(&args) {
        Ok(cli) => cli,
        Err(err) => {
            eprintln!("synth_bench: {err}");
            eprintln!("usage: synth_bench <subcommand> [--duration <sec>]");
            return ExitCode::from(2);
        }
    };
    match execute(cli.kind, cli.duration_sec) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("synth_bench {}: {err}", cli.kind.slug());
            ExitCode::FAILURE
        }
    }
}
