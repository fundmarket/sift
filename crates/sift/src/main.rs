//! Finds unused files, exports and dependencies in an npm workspace.
//!
//! Every module reachable from a package entry point (`main`/`exports`/`bin`,
//! `index.html`, `tests/*.ts`, tool configs and the `entries` in `sift.toml`)
//! is parsed; a file nothing reaches is unused, an export no reachable module
//! imports (and its own module doesn't reference) is unused, and a declared
//! dependency no reachable module of its package names is unused.

mod analyze;
mod config;
#[cfg(test)]
mod fixture;
mod members;
mod parse;
mod resolve;
mod specifier;
mod subpaths;
mod tsconfig;
mod workspace;

use crate::analyze::Located;
use crate::analyze::Report;
use crate::analyze::analyze;
use crate::config::Config;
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
    if !report.unused_files.is_empty() {
        writeln!(out, "Unused files ({})", report.unused_files.len())?;
        for file in &report.unused_files {
            writeln!(out, "  {}", workspace.relative(file).display())?;
        }
        writeln!(out)?;
    }
    for (title, items) in [
        ("Unused exports", &report.unused_exports),
        ("Unused dependencies", &report.unused_dependencies),
        ("Unlisted dependencies", &report.unlisted_dependencies),
        ("Unresolved imports", &report.unresolved_imports),
    ] {
        write_section(out, workspace, title, items)?;
    }
    out.flush()
}

fn write_section(
    out: &mut impl Write,
    workspace: &Workspace,
    title: &str,
    items: &[Located],
) -> std::io::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    writeln!(out, "{title} ({})", items.len())?;
    for item in items {
        let path = workspace.relative(&item.path).display();
        writeln!(out, "  {path}:{}  {}", item.line, item.name)?;
    }
    writeln!(out)
}
