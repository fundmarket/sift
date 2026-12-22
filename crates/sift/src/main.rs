//! Finds unused files, exports and dependencies in an npm workspace.
//!
//! Every module reachable from a package entry point (`main`/`exports`/`bin`,
//! `index.html`, `tests/*.ts`, tool configs, Tailwind CSS plugins and the `entries` in `sift.toml`)
//! is parsed; a file nothing reaches is unused, an export no reachable module
//! imports (and its own module doesn't reference) is unused, and a declared
//! dependency no reachable module of its package names is unused.

mod analyze;
mod config;
mod css;
#[cfg(test)]
mod fixture;
mod installed;
mod manifest;
mod members;
mod parse;
mod quoted;
mod resolve;
mod specifier;
mod subpaths;
mod tsconfig;
mod workspace;

use crate::analyze::Located;
use crate::analyze::Report;
use crate::analyze::analyze;
use crate::config::Config;
use crate::installed::missing_warning;
use crate::workspace::Workspace;
use anyhow::Context;
use clap::Parser;
use std::io::ErrorKind;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    about = "Find unused files, exports and dependencies in an npm workspace",
    version = env!("SIFT_VERSION")
)]
struct Args {
    /// Workspace root, holding the root `package.json`.
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Defaults to `sift.toml` in the workspace root, if there is one.
    #[arg(long)]
    config: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &Args) -> anyhow::Result<bool> {
    let config = match &args.config {
        Some(path) => Config::load(path)?,
        None => Config::load_if_present(&args.root.join("sift.toml"))?,
    };
    let workspace = Workspace::load(&args.root, &config)?;
    if let Some(warning) = missing_warning(&workspace.missing_dependencies()) {
        eprintln!("warning: {warning}");
    }
    let report = analyze(&workspace)?;

    match write_report(&mut std::io::stdout().lock(), &workspace, &report) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(e).context("writing the report"),
        _ => Ok(report.is_empty()),
    }
}

fn write_report(
    out: &mut impl Write,
    workspace: &Workspace,
    report: &Report,
) -> std::io::Result<()> {
    let files = report
        .unused_files
        .iter()
        .map(|file| workspace.relative(file).display().to_string())
        .collect();
    let located = |items: &[Located]| {
        items
            .iter()
            .map(|item| {
                let path = workspace.relative(&item.path).display();
                format!("{path}:{}  {}", item.line, item.name)
            })
            .collect()
    };
    let sections: [(&str, Vec<String>); 5] = [
        ("Unused files", files),
        ("Unused exports", located(&report.unused_exports)),
        ("Unused dependencies", located(&report.unused_dependencies)),
        (
            "Unlisted dependencies",
            located(&report.unlisted_dependencies),
        ),
        ("Unresolved imports", located(&report.unresolved_imports)),
    ];
    for (title, lines) in sections {
        if lines.is_empty() {
            continue;
        }
        writeln!(out, "{title} ({})", lines.len())?;
        for line in lines {
            writeln!(out, "  {line}")?;
        }
        writeln!(out)?;
    }
    out.flush()
}
