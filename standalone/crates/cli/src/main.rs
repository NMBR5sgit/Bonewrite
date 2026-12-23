use bw_core::naming::CLI_BINARY;

fn main() -> std::process::ExitCode {
    // Panic hook (ADR-0034): a panic writes a local, anonymous crash report
    // and says where on stderr; the default hook then prints the panic.
    if let Some(dir) = bw_platform::crash_dir() {
        bw_crash::install(CLI_BINARY, env!("CARGO_PKG_VERSION"), &dir);
    }
    let code = bw_cli::run(std::env::args().skip(1), &mut std::io::stdout().lock(), &mut std::io::stderr().lock());
    std::process::ExitCode::from(u8::try_from(code).unwrap_or(1))
}