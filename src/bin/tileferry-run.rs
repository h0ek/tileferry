use std::env;
use std::process::ExitCode;
use tileferry::runner::{run_original, run_profile, steam_appid, strip_separator};

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--version" {
        println!("tileferry-run {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if args.first().is_some_and(|arg| arg == "--clipboard-event") {
        tileferry::clipboard::handle_event(&args[1..]);
        return ExitCode::SUCCESS;
    }
    let original = strip_separator(args);
    if original.is_empty() {
        eprintln!("tileferry-run: missing command after --");
        return ExitCode::from(2);
    }

    let result = match steam_appid() {
        Some(appid) => run_profile(appid, original),
        None => run_original(original),
    };
    match result {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(error) => {
            eprintln!("tileferry-run: {error}");
            ExitCode::from(1)
        }
    }
}
