use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("doxray: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1).peekable();
    let command = args.next();
    if matches!(
        command.as_deref().and_then(|arg| arg.to_str()),
        Some("-h" | "--help")
    ) {
        println!("Usage: doxray inspect <file>...");
        return Ok(ExitCode::SUCCESS);
    }
    if command.as_deref().and_then(|arg| arg.to_str()) != Some("inspect") || args.peek().is_none() {
        eprintln!("Usage: doxray inspect <file>...");
        return Ok(ExitCode::from(2));
    }

    let mut output = io::stdout().lock();
    let mut failed = false;
    for (index, path) in args.enumerate() {
        let inspection = doxray::inspect_source(index as u64 + 1, Path::new(&path));
        failed |= inspection.status == doxray::Status::Failed;
        serde_json::to_writer(&mut output, &inspection)?;
        writeln!(output)?;
    }
    output.flush()?;
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}
