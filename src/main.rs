use pdf_metadata_cleaner::{Options, Report, Result, clean, load, scan};
use std::{
    env,
    ffi::OsString,
    io::IsTerminal,
    path::{Path, PathBuf},
    process::ExitCode,
};

const USAGE: &str = "Usage:
  pdf-metadata-cleaner inspect INPUT.pdf...
  pdf-metadata-cleaner clean [OPTIONS] INPUT.pdf [OUTPUT.pdf]
  pdf-metadata-cleaner INPUT.pdf...          (or drop files on the program)

Without OUTPUT the result is written next to the input as NAME.clean.pdf.
Existing files are never overwritten.

Options for clean:
  --remove-signatures   delete digital signatures (the file is no longer signed)
  --remove-attachments  delete embedded files
  --remove-annotations  delete comments and markup, not only their authors
  --all                 all three of the above";

fn print_report(report: &Report) {
    println!(
        "  Info dictionary:      {} field(s)",
        report.info_fields.len()
    );
    for (key, value) in &report.info_fields {
        // Escape control characters so a PDF cannot write to the terminal.
        println!("    {}: {}", key.escape_debug(), value.escape_debug());
    }
    println!("  Document ID:          {}", report.document_id);
    println!("  Nested Info:          {}", report.nested_info);
    println!("  XMP packets:          {}", report.xmp);
    println!("  Private editing data: {}", report.private_data);
    println!("  C2PA manifests:       {}", report.c2pa);
    println!("  Signature objects:    {}", report.signatures);
    println!("  Attached files:       {}", report.attachments);
    println!(
        "  Annotations:          {} ({} with author or date)",
        report.annotations, report.annotation_authors
    );
    println!("  Images with metadata: {}", report.images_with_metadata);
    println!("  Saved revisions:      {}", report.revisions);
}

fn print_warnings(report: &Report) {
    for warning in &report.warnings {
        println!("  Warning: {warning}");
    }
}

fn default_output(input: &Path) -> PathBuf {
    let mut name = input.file_stem().unwrap_or_default().to_os_string();
    name.push(".clean.pdf");
    input.with_file_name(name)
}

fn clean_one(input: &Path, output: &Path, options: Options) -> Result<()> {
    let report = clean(input, output, options)?;
    println!("Cleaned {} -> {}", input.display(), output.display());
    print_warnings(&report);
    Ok(())
}

fn run_each(inputs: &[OsString], mut action: impl FnMut(&Path) -> Result<()>) -> Result<()> {
    let mut failed = 0;
    for input in inputs {
        let input = Path::new(input);
        if let Err(error) = action(input) {
            eprintln!("Error: {}: {error}", input.display());
            failed += 1;
        }
    }
    if failed > 0 {
        return Err(format!("{failed} file(s) failed.").into());
    }
    Ok(())
}

fn run(args: &[OsString]) -> Result<()> {
    let Some(first) = args.first() else {
        return Err(USAGE.into());
    };
    if first == "--help" || first == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    if first == "--version" || first == "-V" {
        println!("pdf-metadata-cleaner {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if first == "inspect" && args.len() > 1 {
        return run_each(&args[1..], |input| {
            let report = scan(&load(input)?);
            println!("{}", input.display());
            print_report(&report);
            print_warnings(&report);
            Ok(())
        });
    }
    if first == "clean" {
        let mut options = Options::default();
        let mut paths = Vec::new();
        for argument in &args[1..] {
            match argument.to_str() {
                Some("--remove-signatures") => options.remove_signatures = true,
                Some("--remove-attachments") => options.remove_attachments = true,
                Some("--remove-annotations") => options.remove_annotations = true,
                Some("--all") => {
                    options = Options {
                        remove_signatures: true,
                        remove_attachments: true,
                        remove_annotations: true,
                    }
                }
                Some(flag) if flag.starts_with("--") => {
                    return Err(format!("Unknown option {flag}\n{USAGE}").into());
                }
                _ => paths.push(PathBuf::from(argument)),
            }
        }
        return match paths.as_slice() {
            [input] => clean_one(input, &default_output(input), options),
            [input, output] => clean_one(input, output, options),
            _ => Err(USAGE.into()),
        };
    }
    // Plain file names: what a drag and drop onto the program passes.
    let all_pdf = args.iter().all(|argument| {
        Path::new(argument)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
    });
    if !all_pdf {
        return Err(USAGE.into());
    }
    let result = run_each(args, |input| {
        clean_one(input, &default_output(input), Options::default())
    });
    // Keep the window of a drag and drop open long enough to be read.
    if cfg!(windows) && std::io::stdin().is_terminal() {
        println!("Press Enter to close.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    result
}

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}
