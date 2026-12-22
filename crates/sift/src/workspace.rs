use crate::config::Config;
use crate::config::PackageConfig;
use crate::css::Stylesheet;
use crate::installed::installed_manifest;
use crate::members::package_dirs;
use crate::quoted::quoted;
use crate::resolve::Output;
use crate::resolve::candidates;
use crate::resolve::names_file;
use crate::resolve::normalize;
use crate::resolve::resolve_file;
use crate::resolve::source_for_output;
use crate::specifier::is_bare;
use crate::specifier::package_name;
use crate::subpaths::Subpaths;
use crate::tsconfig;
use crate::tsconfig::Paths;
use anyhow::Context;
use anyhow::bail;
use serde_json::Value;
use std::collections::BTreeSet;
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
    /// Modules run directly (`bin`, `index.html`, tests, tool configs, relative
    /// CSS `@plugin`/`@config`, `sift.toml` entries), whose exports nobody imports.
    pub run_entries: BTreeSet<PathBuf>,
    pub files: BTreeSet<PathBuf>,
    /// Where `tsc` writes the sources, from the tsconfig files.
    pub outputs: Vec<Output>,
    /// Import aliases, from the tsconfig files.
    pub paths: Vec<Paths>,
    /// Packages named outside of imports: tsconfig `types`/`extends`, CSS
    /// `@import`/`@plugin`/`@config`, and commands in `scripts`.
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
                bail!(
                    "{} names package {name:?}, which is not in the workspace",
                    config.path.display()
                );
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

    /// Declared dependencies whose commands are unknown, as they aren't installed.
    pub fn missing_dependencies(&self) -> BTreeSet<&str> {
        self.packages
            .iter()
            .flat_map(|package| {
                package
                    .declared
                    .difference(&package.ignore_dependencies)
                    .filter(|dep| installed_manifest(&self.root, &package.dir, dep).is_none())
            })
            .map(String::as_str)
            .filter(|dep| self.package(dep).is_none())
            .collect()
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
        let files: BTreeSet<PathBuf> = with_extensions(&walked, SOURCE_EXTENSIONS).collect();

        let resolve_path = |path: &str| source_for_output(dir, path, &outputs, &files);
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
        let mut run_entries =
            run_entries(dir, &files, &package_config, &config.path, resolve_path)?;
        run_entries.extend(bin_targets(&manifest).into_iter().filter_map(resolve_path));

        let mut implicit_uses = tsconfigs.packages;
        script_commands(root, dir, &scripts, &declared, &mut implicit_uses);
        for file in with_extensions(&walked, &["css"]).filter(|f| !is_hidden(dir, f)) {
            let text = read_text(&file)?;
            let Stylesheet { imports, modules } = Stylesheet::parse(&text);
            let packages = imports.iter().chain(&modules).filter(|s| is_bare(s));
            implicit_uses.extend(packages.map(|s| package_name(s).to_string()));
            let css_dir = file.parent().unwrap_or(dir);
            run_entries.extend(
                modules
                    .iter()
                    .filter(|s| s.starts_with('.'))
                    .filter_map(|s| source_for_output(css_dir, s, &outputs, &files)),
            );
        }

        Ok(Self {
            name,
            dir: dir.to_path_buf(),
            manifest: manifest_path,
            declared,
            allowed,
            main,
            main_alternatives,
            exports,
            imports,
            run_entries,
            files,
            outputs,
            paths: tsconfigs.paths,
            implicit_uses,
            ignore_dependencies: package_config.ignore_dependencies.into_iter().collect(),
        })
    }

    /// Modules other packages import this package through.
    pub fn public_entries(&self) -> BTreeSet<PathBuf> {
        let main = self.find_module(self.main.as_slice(), &self.files);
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
            .filter_map(|subpath| self.find_module(&self.targets(&subpath), &self.files));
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

    pub fn is_hidden(&self, file: &Path) -> bool {
        is_hidden(&self.dir, file)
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
            .any(|path| names_file(&path))
    }
}

fn dependency_names(manifest: &Value, sections: &[&str]) -> BTreeSet<String> {
    sections
        .iter()
        .filter_map(|section| manifest.get(*section).and_then(Value::as_object))
        .flat_map(|deps| deps.keys().cloned())
        .collect()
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
    files: &BTreeSet<PathBuf>,
    config: &PackageConfig,
    config_path: &Path,
    resolve_path: impl Fn(&str) -> Option<PathBuf>,
) -> anyhow::Result<BTreeSet<PathBuf>> {
    let mut entries = BTreeSet::new();

    let html = dir.join("index.html");
    if html.is_file() {
        let text = read_text(&html)?;
        for src in attribute_values(&text, "src=") {
            if let Some(path) = resolve_path(src.trim_start_matches('/')) {
                entries.insert(path);
            }
        }
    }

    for file in files.iter().filter(|f| !is_hidden(dir, f)) {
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
        let Some(path) = resolve_file(&normalize(&dir.join(entry)), files) else {
            bail!(
                "{}: entry {entry:?} not found in {}",
                config_path.display(),
                dir.display()
            );
        };
        entries.insert(path);
    }
    Ok(entries)
}

/// Whether `file` or a directory between it and `dir` has a name starting with
/// a dot. The tools that own such files load them by convention.
fn is_hidden(dir: &Path, file: &Path) -> bool {
    file.strip_prefix(dir)
        .unwrap_or(file)
        .iter()
        .any(|name| name.as_encoded_bytes().starts_with(b"."))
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
    let manifest = installed_manifest(root, dir, dep).and_then(|p| read_json(&p).ok());
    let unscoped = dep.rsplit('/').next().unwrap_or(dep).to_string();
    match manifest.as_ref().and_then(|m| m.get("bin")) {
        Some(Value::Object(bins)) => bins.keys().cloned().collect(),
        _ => vec![unscoped],
    }
}

fn attribute_values<'a>(text: &'a str, attribute: &str) -> Vec<&'a str> {
    text.split(attribute)
        .skip(1)
        .filter_map(|rest| Some(quoted(rest)?.0))
        .collect()
}

/// Every file in the package except `.git`, those `.gitignore` excludes,
/// dependencies, compiled output and packages nested in it.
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
        .hidden(false)
        .ignore(false)
        .filter_entry(move |entry| {
            entry.file_name() != "node_modules"
                && entry.file_name() != ".git"
                && !skipped.contains(entry.path())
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

fn with_extensions(files: &[PathBuf], extensions: &[&str]) -> impl Iterator<Item = PathBuf> {
    files
        .iter()
        .filter(|f| {
            f.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| extensions.contains(&e))
        })
        .cloned()
}

pub fn read_json(path: &Path) -> anyhow::Result<Value> {
    let text = read_text(path)?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

fn read_text(path: &Path) -> anyhow::Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::write_files;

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
            write_files(
                dir.path(),
                &[
                    ("package.json", r#"{ "workspaces": ["a"] }"#),
                    ("a/package.json", &manifest),
                    (
                        "a/tsconfig.json",
                        r#"{ "compilerOptions": { "outDir": "dist", "rootDir": "src" } }"#,
                    ),
                    ("a/src/cli.ts", ""),
                    ("a/src/other.ts", ""),
                    ("a/bin/b.mjs", ""),
                ],
            );

            let workspace = Workspace::load(dir.path(), &Config::default()).unwrap();

            let package = &workspace.packages[0];
            let expected: BTreeSet<_> = expected.iter().map(|p| package.dir.join(p)).collect();
            assert_eq!(package.run_entries, expected, "{bin}");
        }
    }

    #[test]
    fn unreadable_files_are_named() {
        for file in ["style.css", "index.html"] {
            let dir = tempfile::tempdir().unwrap();
            write_files(
                dir.path(),
                &[
                    ("package.json", r#"{ "workspaces": ["a"] }"#),
                    ("a/package.json", r#"{ "name": "a" }"#),
                ],
            );
            std::fs::write(dir.path().join("a").join(file), b"\xff").unwrap();

            let error = Workspace::load(dir.path(), &Config::default()).unwrap_err();

            assert!(format!("{error:#}").contains(file), "{error:#}");
        }
    }

    #[test]
    fn missing_dependencies_are_installed_nowhere() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        write_files(
            dir.path(),
            &[
                ("node_modules/above/package.json", "{}"),
                ("repo/node_modules/hoisted/package.json", "{}"),
                ("repo/packages/node_modules/between/package.json", "{}"),
                ("repo/packages/a/node_modules/@x/own/package.json", "{}"),
                ("repo/package.json", r#"{ "workspaces": ["packages/*"] }"#),
                (
                    "repo/packages/a/package.json",
                    r#"{
                        "name": "a",
                        "dependencies": { "above": "1", "hoisted": "1", "between": "1", "@x/own": "1", "b": "*" },
                        "devDependencies": { "gone": "1", "ignored": "1" },
                        "peerDependencies": { "peer": "1" }
                    }"#,
                ),
                (
                    "repo/packages/b/package.json",
                    r#"{ "name": "b", "dependencies": { "@x/own": "1", "gone": "1" } }"#,
                ),
            ],
        );
        let config = toml::from_str("[package.a]\nignore-dependencies = [\"ignored\"]\n").unwrap();

        let workspace = Workspace::load(&root, &config).unwrap();

        let missing: Vec<_> = workspace.missing_dependencies().into_iter().collect();
        assert_eq!(missing, ["@x/own", "gone"]);
    }

    #[test]
    fn scripts_run_binaries_installed_above_the_package() {
        let dir = tempfile::tempdir().unwrap();
        write_files(
            dir.path(),
            &[
                (
                    "group/node_modules/typescript/package.json",
                    r#"{ "bin": { "tsc": "bin/tsc" } }"#,
                ),
                ("package.json", r#"{ "workspaces": ["group/a"] }"#),
                (
                    "group/a/package.json",
                    r#"{ "name": "a", "scripts": { "b": "tsc" }, "devDependencies": { "typescript": "1" } }"#,
                ),
            ],
        );

        let workspace = Workspace::load(dir.path(), &Config::default()).unwrap();

        assert!(workspace.packages[0].implicit_uses.contains("typescript"));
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
