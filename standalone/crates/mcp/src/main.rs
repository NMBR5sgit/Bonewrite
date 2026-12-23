//! `bonewrite-mcp`: MCP server on stdin/stdout (see the library docs).

use bw_mcp::{Launch, SERVER_NAME, Server, parse_args, serve, usage};
use std::io::Write;

fn main() {
    let launch = match parse_args(std::env::args().skip(1)) {
        Ok(l) => l,
        Err(m) => {
            eprintln!("error: {m}\n\n{}", usage());
            std::process::exit(2);
        }
    };
    let config = match launch {
        Launch::Help => {
            print!("{}", usage());
            return;
        }
        Launch::Version => {
            println!("{SERVER_NAME} {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Launch::Serve(c) => c,
    };
    eprintln!("{SERVER_NAME} {} ready on stdio", env!("CARGO_PKG_VERSION"));
    let mut server = Server::new(config);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    if let Err(e) = serve(&mut server, &mut input, &mut output) {
        let _ = output.flush();
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
