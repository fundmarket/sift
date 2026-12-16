use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));

    let hash = git(&manifest_dir, &["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    // Release builds set `BUILD_VERSION` to the tag name.
    let version = std::env::var("BUILD_VERSION")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "dev".to_owned());
    println!("cargo:rustc-env=LOPPER_VERSION={version} ({hash})");
    println!("cargo:rerun-if-env-changed=BUILD_VERSION");

    println!("cargo:rerun-if-changed=build.rs");
    for path in watched_git_paths(&manifest_dir) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

/// Files whose changes move `HEAD` to another commit. In a worktree, `HEAD`
/// lives in the per-worktree git dir while branch refs live in the common dir.
fn watched_git_paths(manifest_dir: &Path) -> Vec<PathBuf> {
    let Some(git_dir) = git(manifest_dir, &["rev-parse", "--git-dir"]) else {
        return Vec::new();
    };
    let git_dir = manifest_dir.join(git_dir);
    let common_dir = git(manifest_dir, &["rev-parse", "--git-common-dir"])
        .map_or_else(|| git_dir.clone(), |dir| manifest_dir.join(dir));

    let mut paths = vec![git_dir.join("HEAD")];
    let packed_refs = common_dir.join("packed-refs");
    if packed_refs.exists() {
        paths.push(packed_refs);
    }
    // Cargo reruns on every build while a watched path is missing. That is
    // wanted for a branch that only exists in `packed-refs`, because the next
    // commit on it creates the loose ref file without touching `packed-refs`.
    if let Some(head_ref) = git(manifest_dir, &["symbolic-ref", "-q", "HEAD"]) {
        paths.push(common_dir.join(head_ref));
    }
    paths
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let stdout = String::from_utf8(output.stdout).ok()?;
    let trimmed = stdout.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
