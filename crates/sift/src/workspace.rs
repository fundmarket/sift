use crate::config::Config;
use crate::config::PackageConfig;
use crate::members::package_dirs;
use crate::subpaths::Subpaths;
use crate::tsconfig;
use crate::tsconfig::Output;
use crate::tsconfig::Paths;
use anyhow::Context;
use anyhow::bail;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

pub const SOURCE_EXTENSIONS: &[&str] = &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];

/// Root-level files in a package that a tool loads by convention.
const CONFIG_FILE_PREFIXES: &[&str] = &["vite.config.", "vitest.config.", "tailwind.config."];

const MAIN_ALTERNATIVES: &[&str] = &["module", "types", "typings", "browser", "style"];

#[derive(Debug)]
pub struct Workspace {
    pub root: PathBuf,
    pub packages: Vec<Package>,
}

#[derive(Debug)]
pub struct Package {
    pub name: String,
    pub dir: PathBuf,
    pub manifest: PathBuf,
    /// `dependencies` and `devDependencies`.
    pub declared: BTreeSet<String>,
    /// `declared` plus `peerDependencies` and `optionalDependencies`, which may
    /// be imported but need not be.
    pub allowed: BTreeSet<String>,
    main: Option<String>,
    /// Other fields a tool may find the package's root in.
    main_alternatives: Vec<String>,
    exports: Option<Subpaths>,
    /// `#name` specifiers the package's own modules may import.
    pub imports: Subpaths,
    /// Modules other packages import this package through.
    pub public_entries: BTreeSet<PathBuf>,
    /// Modules run directly (`bin`, `index.html`, tests, tool configs, `sift.toml`
    /// entries), whose exports nobody imports.
    pub run_entries: BTreeSet<PathBuf>,
    pub files: Vec<PathBuf>,
    /// Where `tsc` writes the sources, from the tsconfig files.
    pub outputs: Vec<Output>,
    /// Import aliases, from the tsconfig files.
    pub paths: Vec<Paths>,
    /// Packages named outside of imports: tsconfig `types`/`extends`, CSS
    /// `@import`/`@plugin`, and commands in `scripts`.
    pub implicit_uses: BTreeSet<String>,
    pub ignore_dependencies: BTreeSet<String>,
}

impl Workspace {
    pub fn load(root: &Path, config: &Config) -> anyhow::Result<Self> {
        let root = root
            .canonicalize()
            .with_context(|| format!("resolving {}", root.display()))?;
        let manifest = read_json(&root.join("package.json"))?;
        let Some(globs) = manifest.get("workspaces").and_then(Value::as_array) else {
            bail!(
                "{}: no \"workspaces\" array",
                root.join("package.json").display()
            );
        };

        let globs: Vec<&str> = globs.iter().filter_map(Value::as_str).collect();
        let dirs = package_dirs(&root, &globs)?;

        let mut packages = Vec::new();
        for dir in &dirs {
            packages.push(Package::load(&root, dir, &dirs, config)?);
        }
        for name in config.packages.keys() {
            if !packages.iter().any(|p| &p.name == name) {
                bail!("sift.toml names package {name:?}, which is not in the workspace");
            }
        }
        Ok(Self { root, packages })
    }

    pub fn package(&self, name: &str) -> Option<&Package> {
        self.packages.iter().find(|p| p.name == name)
    }

    /// The innermost package holding `file`.
    pub fn package_of(&self, file: &Path) -> Option<usize> {
        file.ancestors()
            .find_map(|dir| self.packages.iter().position(|p| p.dir == dir))
    }

    /// The module at an absolute path, which may lie in compiled output.
    pub fn module_at(&self, path: &Path, files: &BTreeSet<PathBuf>) -> Option<PathBuf> {
        let package = &self.packages[self.package_of(path)?];
        source_for_output(&package.dir, path.to_str()?, &package.outputs, files)
    }

    pub fn relative<'a>(&self, path: &'a Path) -> &'a Path {
        path.strip_prefix(&self.root).unwrap_or(path)
    }
}

impl Package {
    fn load(
        root: &Path,
        dir: &Path,
        package_dirs: &BTreeSet<PathBuf>,
        config: &Config,
    ) -> anyhow::Result<Self> {
        let manifest_path = dir.join("package.json");
        let manifest = read_json(&manifest_path)?;
        let name = manifest
            .get("name")
            .and_then(Value::as_str)
            .with_context(|| format!("{}: no \"name\"", manifest_path.display()))?
            .to_string();
        let package_config = config.packages.get(&name).cloned().unwrap_or_default();

        let declared = dependency_names(&manifest, &["dependencies", "devDependencies"]);
        let mut allowed =
            dependency_names(&manifest, &["peerDependencies", "optionalDependencies"]);
        allowed.extend(declared.iter().cloned());

        let tsconfigs = tsconfig::load(dir)?;
        let outputs = tsconfigs.outputs;
        let walked = walk(dir, &outputs, package_dirs)?;
        let files = with_extensions(&walked, SOURCE_EXTENSIONS);
        let file_set: BTreeSet<PathBuf> = files.iter().cloned().collect();

        let resolve_path = |path: &str| source_for_output(dir, path, &outputs, &file_set);
        let main = manifest
            .get("main")
            .and_then(Value::as_str)
            .map(str::to_string);
        let main_alternatives = MAIN_ALTERNATIVES
            .iter()
            .filter_map(|field| manifest.get(*field).and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        let exports = Subpaths::from_exports(manifest.get("exports"));
        let imports = Subpaths::from_imports(manifest.get("imports"));
        let scripts: Vec<String> = manifest
            .get("scripts")
            .and_then(Value::as_object)
            .map_or_default(|s| {
                s.values()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            });
        let mut run_entries = run_entries(dir, &files, &package_config, resolve_path)?;
        run_entries.extend(bin_targets(&manifest).into_iter().filter_map(resolve_path));

        let mut implicit_uses = tsconfigs.packages;
        script_commands(root, dir, &scripts, &declared, &mut implicit_uses);
        css_uses(&with_extensions(&walked, &["css"]), &mut implicit_uses)?;

        let mut package = Self {
            name,
            dir: dir.to_path_buf(),
            manifest: manifest_path,
            declared,
            allowed,
            main,
            main_alternatives,
            exports,
            imports,
            public_entries: BTreeSet::new(),
            run_entries,
            files,
            outputs,
            paths: tsconfigs.paths,
            implicit_uses,
            ignore_dependencies: package_config.ignore_dependencies.into_iter().collect(),
        };
        package.public_entries = package.find_public_entries(&file_set);
        Ok(package)
    }

    fn find_public_entries(&self, files: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
        let main = self.find_module(self.main.as_slice(), files);
        let exported = self
            .exports
            .iter()
            .flat_map(|exports| {
                let matched = self
                    .files
                    .iter()
                    .flat_map(|f| self.names_of(f))
                    .flat_map(|name| exports.subpaths_naming(&name));
                exports.keys().map(str::to_string).chain(matched)
            })
            .filter_map(|subpath| self.find_module(&self.targets(&subpath), files));
        main.into_iter().chain(exported).collect()
    }

    /// The paths a manifest may name a source file by, relative to the
    /// package: its own and its compiled output's, with any extension
    /// `resolve_file` maps back to it.
    fn names_of(&self, file: &Path) -> BTreeSet<String> {
        let compiled = self
            .outputs
            .iter()
            .filter_map(|o| Some(o.out_dir.join(file.strip_prefix(&o.root_dir).ok()?)));
        let mut names = BTreeSet::new();
        for path in std::iter::once(file.to_path_buf()).chain(compiled) {
            let Some(name) = path.strip_prefix(&self.dir).ok().and_then(Path::to_str) else {
                continue;
            };
            let name = name.replace(std::path::MAIN_SEPARATOR, "/");
            let stem = [".d.ts", ".d.mts", ".d.cts"]
                .iter()
                .find_map(|ext| name.strip_suffix(ext))
                .or_else(|| name.rsplit_once('.').map(|(stem, _)| stem))
                .unwrap_or(&name);
            for ext in [
                "", ".js", ".jsx", ".mjs", ".cjs", ".d.ts", ".d.mts", ".d.cts",
            ] {
                names.insert(format!("{stem}{ext}"));
            }
            if let Some(directory) = stem.strip_suffix("/index") {
                names.insert(directory.to_string());
            }
            names.insert(name);
        }
        names
    }

    /// The paths `import "<name>/<subpath>"` can stand for.
    pub fn targets(&self, subpath: &str) -> Vec<String> {
        match &self.exports {
            Some(exports) => {
                let mut targets = exports.targets(subpath);
                if subpath == "." && !targets.is_empty() {
                    targets.extend(self.main.clone());
                }
                targets
            }
            None if subpath == "." => self
                .main
                .iter()
                .chain(&self.main_alternatives)
                .cloned()
                .chain([".".to_string()])
                .collect(),
            None => vec![subpath.to_string()],
        }
    }

    /// The first module among `targets`, preferring one with code over a
    /// declaration file that only describes it.
    pub fn find_module(&self, targets: &[String], files: &BTreeSet<PathBuf>) -> Option<PathBuf> {
        let modules: Vec<PathBuf> = targets
            .iter()
            .filter_map(|t| source_for_output(&self.dir, t, &self.outputs, files))
            .collect();
        modules
            .iter()
            .find(|m| !is_declaration(m))
            .or(modules.first())
            .cloned()
    }

    /// Whether any of `targets` names an existing file, be it a stylesheet,
    /// data or compiled output without a source.
    pub fn has_file(&self, targets: &[String]) -> bool {
        targets
            .iter()
            .flat_map(|t| candidates(&self.dir, t, &self.outputs))
            .flat_map(|path| {
                let json = [path.with_added_extension("json"), path.join("index.json")];
                file_candidates(&path).into_iter().chain(json)
            })
            .any(|path| path.is_file())
    }
}

fn dependency_names(manifest: &Value, sections: &[&str]) -> BTreeSet<String> {
    sections
        .iter()
        .filter_map(|section| manifest.get(*section).and_then(Value::as_object))
        .flat_map(|deps| deps.keys().cloned())
        .collect()
}

/// The source behind a path in a manifest or `index.html`, which often names the
/// compiled output (`dist/x.js`) rather than the source (`src/x.ts`).
fn source_for_output(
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
fn candidates(dir: &Path, path: &str, outputs: &[Output]) -> Vec<PathBuf> {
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

/// The files `bin` names, either one or an object of command name → path.
fn bin_targets(manifest: &Value) -> Vec<&str> {
    match manifest.get("bin") {
        Some(Value::String(path)) => vec![path],
        Some(Value::Object(bins)) => bins.values().filter_map(Value::as_str).collect(),
        _ => vec![],
    }
}

fn run_entries(
    dir: &Path,
    files: &[PathBuf],
    config: &PackageConfig,
    resolve_path: impl Fn(&str) -> Option<PathBuf>,
) -> anyhow::Result<BTreeSet<PathBuf>> {
    let file_set: BTreeSet<PathBuf> = files.iter().cloned().collect();
    let mut entries = BTreeSet::new();

    let html = dir.join("index.html");
    if html.is_file() {
        let text = std::fs::read_to_string(&html)?;
        for src in attribute_values(&text, "src=") {
            if let Some(path) = resolve_path(src.trim_start_matches('/')) {
                entries.insert(path);
            }
        }
    }

    for file in files {
        let relative = file.strip_prefix(dir).unwrap_or(file);
        let in_tests_root = relative.parent() == Some(Path::new("tests"));
        let is_config = relative.parent() == Some(Path::new(""))
            && relative
                .to_str()
                .is_some_and(|f| CONFIG_FILE_PREFIXES.iter().any(|p| f.starts_with(p)));
        if in_tests_root || is_config || is_declaration(file) {
            entries.insert(file.clone());
        }
    }

    for entry in &config.entries {
        let Some(path) = resolve_file(&normalize(&dir.join(entry)), &file_set) else {
            bail!("sift.toml: entry {entry:?} not found in {}", dir.display());
        };
        entries.insert(path);
    }
    Ok(entries)
}

pub fn is_declaration(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|p| p.ends_with(".d.ts") || p.ends_with(".d.mts") || p.ends_with(".d.cts"))
}

fn tokens(script: &str) -> impl Iterator<Item = &str> {
    script
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')'))
        .map(|t| t.trim_matches(|c| c == '\'' || c == '"'))
        .filter(|t| !t.is_empty())
}

/// Dependencies run from `scripts`, either by one of their binaries
/// (`tsc` → `typescript`) or by name (`node --import tsx`).
fn script_commands(
    root: &Path,
    dir: &Path,
    scripts: &[String],
    declared: &BTreeSet<String>,
    uses: &mut BTreeSet<String>,
) {
    let words: BTreeSet<&str> = scripts.iter().flat_map(|s| tokens(s)).collect();
    for dep in declared {
        let bins = binaries(root, dir, dep);
        if words.contains(dep.as_str()) || bins.iter().any(|b| words.contains(b.as_str())) {
            uses.insert(dep.clone());
        }
    }
}

fn binaries(root: &Path, dir: &Path, dep: &str) -> Vec<String> {
    let manifest = [dir, root]
        .iter()
        .map(|d| d.join("node_modules").join(dep).join("package.json"))
        .find(|p| p.is_file())
        .and_then(|p| read_json(&p).ok());
    let unscoped = dep.rsplit('/').next().unwrap_or(dep).to_string();
    match manifest.as_ref().and_then(|m| m.get("bin")) {
        Some(Value::Object(bins)) => bins.keys().cloned().collect(),
        _ => vec![unscoped],
    }
}

fn css_uses(css: &[PathBuf], uses: &mut BTreeSet<String>) -> anyhow::Result<()> {
    for file in css {
        let text = std::fs::read_to_string(file)?;
        for at_rule in ["@import", "@plugin"] {
            for rest in text.split(at_rule).skip(1) {
                let rest = rest.trim_start();
                let Some(quote) = rest.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
                    continue;
                };
                if let Some(spec) = rest[1..].split(quote).next()
                    && is_bare(spec)
                {
                    uses.insert(package_name(spec).to_string());
                }
            }
        }
    }
    Ok(())
}

fn attribute_values<'a>(text: &'a str, attribute: &str) -> Vec<&'a str> {
    text.split(attribute)
        .skip(1)
        .filter_map(|rest| {
            let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            rest[1..].split(quote).next()
        })
        .collect()
}

/// Every file in the package except those `.gitignore` excludes, dependencies,
/// compiled output and packages nested in it.
fn walk(
    dir: &Path,
    outputs: &[Output],
    package_dirs: &BTreeSet<PathBuf>,
) -> anyhow::Result<Vec<PathBuf>> {
    let skipped: BTreeSet<PathBuf> = outputs
        .iter()
        .map(|o| o.out_dir.clone())
        .chain(package_dirs.iter().filter(|d| *d != dir).cloned())
        .collect();
    let walker = ignore::WalkBuilder::new(dir)
        .git_global(false)
        .git_exclude(false)
        .ignore(false)
        .filter_entry(move |entry| {
            entry.file_name() != "node_modules" && !skipped.contains(entry.path())
        })
        .build();
    let mut files = Vec::new();
    for entry in walker {
        let entry = entry.with_context(|| format!("walking {}", dir.display()))?;
        if entry.file_type().is_some_and(|t| t.is_file()) {
            files.push(entry.into_path());
        }
    }
    files.sort();
    Ok(files)
}

fn with_extensions(files: &[PathBuf], extensions: &[&str]) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|f| {
            f.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| extensions.contains(&e))
        })
        .cloned()
        .collect()
}

pub fn read_json(path: &Path) -> anyhow::Result<Value> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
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

pub fn is_bare(specifier: &str) -> bool {
    !specifier.starts_with('.') && !specifier.starts_with('/') && !specifier.contains(':')
}

/// `@scope/name/sub` → `@scope/name`, `name/sub` → `name`.
pub fn package_name(specifier: &str) -> &str {
    let mut parts = specifier.splitn(3, '/');
    let first = parts.next().unwrap_or_default();
    let end = if first.starts_with('@') {
        parts
            .next()
            .map_or(first.len(), |second| first.len() + 1 + second.len())
    } else {
        first.len()
    };
    &specifier[..end]
}

/// `luxon` → `@types/luxon`, `@koa/router` → `@types/koa__router`.
pub fn types_package(name: &str) -> String {
    match name.strip_prefix('@') {
        Some(scoped) => format!("@types/{}", scoped.replace('/', "__")),
        None => format!("@types/{name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names() {
        assert_eq!(package_name("luxon"), "luxon");
        assert_eq!(package_name("vite/client"), "vite");
        assert_eq!(package_name("@sentry/node"), "@sentry/node");
        assert_eq!(package_name("@fundmarket/trpc/admin"), "@fundmarket/trpc");
        assert_eq!(types_package("@koa/router"), "@types/koa__router");
    }

    #[test]
    fn bin_targets_are_run_entries() {
        for (bin, expected) in [
            (r#""./dist/cli.js""#, &["src/cli.ts"][..]),
            (
                r#"{ "a": "dist/cli.js", "b": "./bin/b.mjs", "c": "./bin/gone.js" }"#,
                &["bin/b.mjs", "src/cli.ts"],
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let manifest = format!(r#"{{ "name": "a", "bin": {bin} }}"#);
            for (path, text) in [
                ("package.json", r#"{ "workspaces": ["a"] }"#),
                ("a/package.json", &manifest),
                (
                    "a/tsconfig.json",
                    r#"{ "compilerOptions": { "outDir": "dist", "rootDir": "src" } }"#,
                ),
                ("a/src/cli.ts", ""),
                ("a/src/other.ts", ""),
                ("a/bin/b.mjs", ""),
            ] {
                let path = dir.path().join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }

            let workspace = Workspace::load(dir.path(), &Config::default()).unwrap();

            let package = &workspace.packages[0];
            let expected: BTreeSet<_> = expected.iter().map(|p| package.dir.join(p)).collect();
            assert_eq!(package.run_entries, expected, "{bin}");
        }
    }

    #[test]
    fn script_tokens() {
        let t: Vec<_> =
            tokens("node --watch --import tsx --import ./src/instrument.ts ./src/index.ts && tsc")
                .collect();
        assert_eq!(
            t,
            [
                "node",
                "--watch",
                "--import",
                "tsx",
                "--import",
                "./src/instrument.ts",
                "./src/index.ts",
                "tsc"
            ]
        );
    }
}
