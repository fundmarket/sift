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
use crate::analyze::analyze;
use crate::config::Config;
use crate::workspace::Workspace;
use clap::Parser;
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

    let rel = |p: &std::path::Path| workspace.relative(p).display().to_string();
    let section = |title: &str, items: &[Located]| {
        if items.is_empty() {
            return;
        }
        println!("{title} ({})", items.len());
        for item in items {
            println!("  {}:{}  {}", rel(&item.path), item.line, item.name);
        }
        println!();
    };

    if !report.unused_files.is_empty() {
        println!("Unused files ({})", report.unused_files.len());
        for file in &report.unused_files {
            println!("  {}", rel(file));
        }
        println!();
    }
    section("Unused exports", &report.unused_exports);
    section("Unused dependencies", &report.unused_dependencies);
    section("Unlisted dependencies", &report.unlisted_dependencies);
    section("Unresolved imports", &report.unresolved_imports);

    Ok(report.is_empty())
}
