use std::collections::BTreeSet;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

/// Where `tsc` writes the sources under `root_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub out_dir: PathBuf,
    pub root_dir: PathBuf,
}

impl Output {
    /// `<out_dir>/x.js` → `<root_dir>/x.js`; extension substitution is left to
    /// module resolution.
    pub fn source_of(&self, path: &Path) -> Option<PathBuf> {
        path.strip_prefix(&self.out_dir)
            .ok()
            .map(|rest| self.root_dir.join(rest))
    }
}

/// The source behind a path in a manifest or `index.html`, which often names the
/// compiled output (`dist/x.js`) rather than the source (`src/x.ts`).
pub fn source_for_output(
    dir: &Path,
    path: &str,
    outputs: &[Output],
    files: &BTreeSet<PathBuf>,
) -> Option<PathBuf> {
    candidates(dir, path, outputs)
        .iter()
        .find_map(|candidate| resolve_file(candidate, files))
}

/// `path` itself and where its sources would be if it is compiled output.
pub fn candidates(dir: &Path, path: &str, outputs: &[Output]) -> Vec<PathBuf> {
    let path = normalize(&dir.join(path));
    let sources: Vec<PathBuf> = outputs.iter().filter_map(|o| o.source_of(&path)).collect();
    std::iter::once(path).chain(sources).collect()
}

/// A file path as written in an import or an entry, with TypeScript's
/// extension substitution (`./x.js` for `./x.ts`) and index lookup.
pub fn resolve_file(base: &Path, files: &BTreeSet<PathBuf>) -> Option<PathBuf> {
    file_candidates(base)
        .into_iter()
        .find(|c| files.contains(c))
}

/// Whether `base` names an existing file, be it a module or not, as an import
/// may write it: also without its extension or through a directory.
pub fn names_file(base: &Path) -> bool {
    let others = [
        base.with_added_extension("json"),
        base.with_added_extension("node"),
        base.join("index.json"),
    ];
    file_candidates(base)
        .iter()
        .chain(&others)
        .any(|path| path.is_file())
}

fn file_candidates(base: &Path) -> Vec<PathBuf> {
    let base_str = base.to_string_lossy();
    let mut candidates = Vec::new();
    for (js, ts) in [
        (".js", &[".ts", ".tsx"][..]),
        (".jsx", &[".tsx"]),
        (".mjs", &[".mts"]),
        (".cjs", &[".cts"]),
    ] {
        if let Some(stem) = base_str.strip_suffix(js) {
            candidates.extend(ts.iter().map(|ext| PathBuf::from(format!("{stem}{ext}"))));
        }
    }
    candidates.push(base.to_path_buf());
    for (declaration, ts) in [
        (".d.ts", &[".ts", ".tsx"][..]),
        (".d.mts", &[".mts"]),
        (".d.cts", &[".cts"]),
    ] {
        if let Some(stem) = base_str.strip_suffix(declaration) {
            candidates.extend(ts.iter().map(|ext| PathBuf::from(format!("{stem}{ext}"))));
        }
    }
    for ext in [".ts", ".tsx", ".d.ts", ".js", ".jsx"] {
        candidates.push(PathBuf::from(format!("{base_str}{ext}")));
    }
    for index in ["index.ts", "index.tsx", "index.js"] {
        candidates.push(base.join(index));
    }
    candidates
}

/// Lexically resolves `.` and `..`; does not follow symlinks.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}
