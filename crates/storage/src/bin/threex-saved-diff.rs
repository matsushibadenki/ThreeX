//! Inspect retained checkpoints without opening the document for editing.
use std::{env, ffi::OsStr, io, process::ExitCode};
use threex_storage::DocumentStore;

const USAGE: &str = "threex-saved-diff DOCUMENT_DIRECTORY [FROM_GENERATION TO_GENERATION]";

fn generation(value: &OsStr) -> Result<u64, String> {
    value
        .to_str()
        .and_then(|s| s.parse().ok())
        .filter(|&g| g > 0)
        .ok_or_else(|| format!("Expected a positive generation number. {USAGE}"))
}

fn run() -> Result<(), String> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    let report = match args.as_slice() {
        [dir] => DocumentStore::new(dir).latest_saved_changes(),
        [dir, from, to] => DocumentStore::new(dir)
            .compare_generations(generation(from)?, generation(to)?)
            .map(Some),
        _ => return Err(USAGE.to_owned()),
    }
    .map_err(|error| format!("Could not compare saved generations: {error:?}"))?;
    serde_json::to_writer_pretty(io::stdout().lock(), &report)
        .map_err(|error| error.to_string())?;
    println!();
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
