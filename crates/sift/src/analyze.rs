use crate::parse::Binding;
use crate::parse::ModuleFacts;
use crate::parse::parse_file;
use crate::workspace::Workspace;
use crate::workspace::is_bare;
use crate::workspace::is_declaration;
use crate::workspace::normalize;
use crate::workspace::package_name;
use crate::workspace::resolve_file;
use crate::workspace::types_package;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::Path;
use std::path::PathBuf;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub unused_files: Vec<PathBuf>,
    pub unused_exports: Vec<Located>,
    pub unused_dependencies: Vec<Located>,
    pub unlisted_dependencies: Vec<Located>,
    pub unresolved_imports: Vec<Located>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Located {
    pub path: PathBuf,
    pub line: u32,
    pub name: String,
}

impl Report {
    pub fn is_empty(&self) -> bool {
        self.unused_files.is_empty()
            && self.unused_exports.is_empty()
            && self.unused_dependencies.is_empty()
            && self.unlisted_dependencies.is_empty()
            && self.unresolved_imports.is_empty()
    }
}

#[derive(Debug, Clone)]
enum Target {
    Module(usize),
    /// A bare specifier; `module` is set when it names a module in the workspace,
    /// `unresolved` when it names a workspace package but no file in it.
    Package {
        name: String,
        module: Option<usize>,
        unresolved: bool,
    },
    /// A `#name` import, whose conditions can name a module as well as packages.
    Conditional(Vec<Target>),
    /// A Node.js module, named with the `node:` prefix.
    Builtin,
    /// Any other URL-like specifier (`virtual:`, `data:`, `https:`).
    External,
    Asset,
    Unresolved,
}

impl Target {
    fn module(&self) -> Option<usize> {
        match self {
            Self::Conditional(targets) => targets.iter().find_map(Self::module),
            Self::Module(m)
            | Self::Package {
                module: Some(m), ..
            } => Some(*m),
            _ => None,
        }
    }

    fn is_unresolved(&self) -> bool {
        match self {
            Self::Conditional(targets) => targets.iter().all(Self::is_unresolved),
            Self::Package { unresolved, .. } => *unresolved,
            Self::Unresolved => true,
            _ => false,
        }
    }

    fn alternatives(&self) -> &[Self] {
        match self {
            Self::Conditional(targets) => targets,
            target => std::slice::from_ref(target),
        }
    }
}

struct Module {
    path: PathBuf,
    package: usize,
    facts: ModuleFacts,
    targets: HashMap<String, Target>,
    /// In the order of `facts.type_requests`.
    type_targets: Vec<Target>,
    url_targets: Vec<usize>,
}

impl Module {
    /// Modules named for their types or by URL, any of whose exports may be used.
    fn referenced(&self) -> impl Iterator<Item = usize> {
        self.type_targets
            .iter()
            .filter_map(Target::module)
            .chain(self.url_targets.iter().copied())
    }
}

pub fn analyze(workspace: &Workspace) -> anyhow::Result<Report> {
    let files: BTreeSet<PathBuf> = workspace
        .packages
        .iter()
        .flat_map(|p| p.files.iter().cloned())
        .collect();
    let ids: HashMap<PathBuf, usize> = files
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, p)| (p, i))
        .collect();

    let mut modules = Vec::with_capacity(files.len());
    for path in &files {
        let facts = parse_file(path)?;
        let package = workspace
            .package_of(path)
            .expect("files come from packages");
        modules.push(Module {
            path: path.clone(),
            package,
            facts,
            targets: HashMap::new(),
            type_targets: Vec::new(),
            url_targets: Vec::new(),
        });
    }
    for module in &mut modules {
        let specifiers: BTreeSet<&str> = module
            .facts
            .requests
            .iter()
            .map(|r| r.specifier.as_str())
            .collect();
        module.targets = specifiers
            .into_iter()
            .map(|s| {
                (
                    s.to_string(),
                    resolve(workspace, &files, &ids, &module.path, s),
                )
            })
            .collect();
        module.type_targets = module
            .facts
            .type_requests
            .iter()
            .map(|r| match package_name(&r.specifier) {
                // `types="node"` names `@types/node`, not the npm package `node`.
                "node" => Target::Builtin,
                _ => resolve(workspace, &files, &ids, &module.path, &r.specifier),
            })
            .collect();
        module.url_targets = module
            .facts
            .urls
            .iter()
            .filter_map(|url| resolve_url(workspace, &files, &ids, &module.path, url))
            .collect();
    }

    let run_entries: HashSet<usize> = workspace
        .packages
        .iter()
        .flat_map(|p| &p.run_entries)
        .filter_map(|p| ids.get(p).copied())
        .collect();
    let roots = workspace
        .packages
        .iter()
        .flat_map(|p| &p.public_entries)
        .filter_map(|p| ids.get(p).copied())
        .chain(run_entries.iter().copied());
    let reachable = reachable(&modules, roots);

    let mut marker = Marker {
        modules: &modules,
        used: HashSet::new(),
        all: HashSet::new(),
    };
    for &m in &reachable {
        let module = &modules[m];
        for u in &module.facts.uses {
            let Some(target) = module.targets.get(&u.specifier).and_then(Target::module) else {
                continue;
            };
            match &u.binding {
                Binding::Named(name) => marker.mark(target, name),
                Binding::All => marker.mark_all(target),
            }
        }
        for target in module.referenced() {
            marker.mark_all(target);
        }
    }

    let mut report = Report::default();
    for (m, module) in modules.iter().enumerate() {
        if !reachable.contains(&m) {
            if !is_declaration(&module.path) {
                report.unused_files.push(module.path.clone());
            }
            continue;
        }
        let requests = module
            .facts
            .requests
            .iter()
            .filter_map(|r| Some((r, module.targets.get(&r.specifier)?)));
        let type_requests = module.facts.type_requests.iter().zip(&module.type_targets);
        for (r, target) in requests.chain(type_requests) {
            if target.is_unresolved() {
                report.unresolved_imports.push(Located {
                    path: module.path.clone(),
                    line: r.line,
                    name: r.specifier.clone(),
                });
            }
        }
        if run_entries.contains(&m) || marker.all.contains(&m) {
            continue;
        }
        let unused_exports = module
            .facts
            .exports
            .iter()
            .filter(|e| !e.used_in_file)
            .map(|e| (e.line, &e.name))
            .chain(module.facts.reexports.iter().map(|r| (r.line, &r.name)))
            .filter(|(_, name)| !marker.used.contains(&(m, (*name).clone())));
        for (line, name) in unused_exports {
            report.unused_exports.push(Located {
                path: module.path.clone(),
                line,
                name: name.clone(),
            });
        }
    }

    dependencies(workspace, &modules, &reachable, &mut report);

    report.unused_files.sort();
    report.unused_exports.sort();
    let mut seen = HashSet::new();
    report
        .unused_exports
        .retain(|e| seen.insert((e.path.clone(), e.name.clone())));
    report.unused_dependencies.sort();
    report.unlisted_dependencies.sort();
    report.unresolved_imports.sort();
    report.unresolved_imports.dedup();
    Ok(report)
}

fn resolve(
    workspace: &Workspace,
    files: &BTreeSet<PathBuf>,
    ids: &HashMap<PathBuf, usize>,
    from: &Path,
    specifier: &str,
) -> Target {
    if let Some(target) = resolve_alias(workspace, files, ids, from, specifier) {
        return target;
    }
    let specifier = without_query(specifier);
    if specifier.starts_with("node:") {
        return Target::Builtin;
    }
    if specifier.starts_with('.') || specifier.starts_with('/') {
        let base = normalize(&from.parent().unwrap_or(Path::new("")).join(specifier));
        return match resolve_file(&base, files) {
            Some(path) => Target::Module(ids[&path]),
            None if is_asset(&base) => Target::Asset,
            None => Target::Unresolved,
        };
    }
    if specifier.starts_with('#') {
        return resolve_subpath_import(workspace, files, ids, from, specifier);
    }
    if !is_bare(specifier) {
        return Target::External;
    }
    let name = package_name(specifier);
    let (module, unresolved) = match workspace.package(name) {
        Some(package) => {
            let targets = package.targets(&format!(".{}", &specifier[name.len()..]));
            let module = package.find_module(&targets, files);
            let unresolved = module.is_none() && !package.has_file(&targets);
            (module, unresolved)
        }
        None => (None, false),
    };
    Target::Package {
        name: name.to_string(),
        module: module.map(|p| ids[&p]),
        unresolved,
    }
}

/// Drops the query and fragment. A leading `#` marks a subpath import or an
/// alias, not a fragment.
fn without_query(specifier: &str) -> &str {
    let end = specifier
        .char_indices()
        .skip(1)
        .find(|(_, c)| matches!(c, '?' | '#'))
        .map_or(specifier.len(), |(i, _)| i);
    &specifier[..end]
}

/// Resolves a specifier through the `paths` of the importing package's tsconfig
/// files. Which config covers a module is unknown, so each is tried in turn.
fn resolve_alias(
    workspace: &Workspace,
    files: &BTreeSet<PathBuf>,
    ids: &HashMap<PathBuf, usize>,
    from: &Path,
    specifier: &str,
) -> Option<Target> {
    if specifier.starts_with('.') {
        return None;
    }
    let specifier = without_query(specifier);
    let package = &workspace.packages[workspace.package_of(from)?];
    let target = package
        .paths
        .iter()
        .flat_map(|paths| paths.candidates(specifier))
        // An alias into `node_modules` only picks a dependency's types.
        .filter(|path| !path.components().any(|c| c.as_os_str() == "node_modules"))
        .find_map(|path| match workspace.module_at(&path, files) {
            Some(module) => Some(Target::Module(ids[&module])),
            None => path.is_file().then_some(Target::Asset),
        })?;
    let name = package_name(specifier);
    if package.declared.contains(name) {
        // The alias only redirects type checking; at run time the import still
        // loads the declared package.
        return Some(Target::Package {
            name: name.to_string(),
            module: target.module(),
            unresolved: false,
        });
    }
    Some(target)
}

/// A file that exists but isn't a module of the workspace, including those
/// `require` finds without an extension or through a directory.
fn is_asset(base: &Path) -> bool {
    base.is_file()
        || ["json", "node"]
            .iter()
            .any(|ext| PathBuf::from(format!("{}.{ext}", base.display())).is_file())
        || ["package.json", "index.json"]
            .iter()
            .any(|index| base.join(index).is_file())
}

/// The module a relative URL names, if any. A URL of a directory means the
/// directory itself, not its index module.
fn resolve_url(
    workspace: &Workspace,
    files: &BTreeSet<PathBuf>,
    ids: &HashMap<PathBuf, usize>,
    from: &Path,
    url: &str,
) -> Option<usize> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    if from.parent()?.join(path).is_dir() {
        return None;
    }
    resolve(workspace, files, ids, from, url).module()
}

/// `#name`, through the `imports` of the package `from` is in.
fn resolve_subpath_import(
    workspace: &Workspace,
    files: &BTreeSet<PathBuf>,
    ids: &HashMap<PathBuf, usize>,
    from: &Path,
    specifier: &str,
) -> Target {
    let Some(package) = workspace.package_of(from).map(|p| &workspace.packages[p]) else {
        return Target::Unresolved;
    };
    let (paths, specifiers): (Vec<String>, Vec<String>) = package
        .imports
        .targets(specifier)
        .into_iter()
        .partition(|t| t.starts_with('.'));
    let own = match package.find_module(&paths, files) {
        Some(path) => Target::Module(ids[&path]),
        None if package.has_file(&paths) => Target::Asset,
        None => Target::Unresolved,
    };
    let others = specifiers
        .iter()
        // A target can't be another subpath import.
        .filter(|s| !s.starts_with('#'))
        .map(|s| resolve(workspace, files, ids, from, s));
    Target::Conditional(std::iter::once(own).chain(others).collect())
}

fn reachable(modules: &[Module], roots: impl Iterator<Item = usize>) -> HashSet<usize> {
    let mut seen = HashSet::new();
    let mut queue: VecDeque<usize> = roots.collect();
    while let Some(m) = queue.pop_front() {
        if !seen.insert(m) {
            continue;
        }
        queue.extend(modules[m].targets.values().filter_map(Target::module));
        queue.extend(modules[m].referenced());
    }
    seen
}

/// Propagates uses of exported names through re-exports to the modules that
/// declare them.
struct Marker<'a> {
    modules: &'a [Module],
    used: HashSet<(usize, String)>,
    /// Modules whose every export counts as used.
    all: HashSet<usize>,
}

impl Marker<'_> {
    fn mark(&mut self, m: usize, name: &str) {
        if !self.used.insert((m, name.to_string())) {
            return;
        }
        let modules = self.modules;
        let module = &modules[m];
        if module.facts.exports.iter().any(|e| e.name == name) {
            return;
        }
        if let Some(r) = module.facts.reexports.iter().find(|r| r.name == name) {
            if let Some(target) = module.targets.get(&r.specifier).and_then(Target::module) {
                match &r.binding {
                    Binding::Named(imported) => self.mark(target, imported),
                    Binding::All => self.mark_all(target),
                }
            }
            return;
        }
        if name != "default" {
            let stars: Vec<usize> = module
                .facts
                .stars
                .iter()
                .filter_map(|s| module.targets.get(s).and_then(Target::module))
                .collect();
            for target in stars {
                self.mark(target, name);
            }
        }
    }

    fn mark_all(&mut self, m: usize) {
        if !self.all.insert(m) {
            return;
        }
        let modules = self.modules;
        let module = &modules[m];
        let names: Vec<String> = module
            .facts
            .exports
            .iter()
            .map(|e| e.name.clone())
            .chain(module.facts.reexports.iter().map(|r| r.name.clone()))
            .collect();
        for name in names {
            self.mark(m, &name);
        }
        let stars: Vec<usize> = module
            .facts
            .stars
            .iter()
            .filter_map(|s| module.targets.get(s).and_then(Target::module))
            .collect();
        for target in stars {
            self.mark_all(target);
        }
    }
}

fn dependencies(
    workspace: &Workspace,
    modules: &[Module],
    reachable: &HashSet<usize>,
    report: &mut Report,
) {
    let mut used: Vec<BTreeSet<String>> = workspace
        .packages
        .iter()
        .map(|p| p.implicit_uses.clone())
        .collect();
    let mut unlisted: BTreeMap<(PathBuf, String), u32> = BTreeMap::new();

    for &m in reachable {
        let module = &modules[m];
        let package = &workspace.packages[module.package];
        for r in &module.facts.requests {
            let targets = module
                .targets
                .get(&r.specifier)
                .map_or(&[][..], Target::alternatives);
            for target in targets {
                match target {
                    Target::Package { name, .. } => {
                        used[module.package].insert(name.clone());
                        used[module.package].insert(types_package(name));
                        if name != &package.name && !package.allowed.contains(name) {
                            unlisted
                                .entry((module.path.clone(), name.clone()))
                                .or_insert(r.line);
                        }
                    }
                    Target::Builtin => {
                        used[module.package].insert("@types/node".to_string());
                    }
                    _ => {}
                }
            }
        }
        for (r, target) in module.facts.type_requests.iter().zip(&module.type_targets) {
            for target in target.alternatives() {
                match target {
                    Target::Package { name, .. } => {
                        let types = types_package(name);
                        let is_declared =
                            package.allowed.contains(name) || package.allowed.contains(&types);
                        if name != &package.name && !is_declared {
                            unlisted
                                .entry((module.path.clone(), name.clone()))
                                .or_insert(r.line);
                        }
                        used[module.package].insert(name.clone());
                        used[module.package].insert(types);
                    }
                    Target::Builtin => {
                        used[module.package].insert("@types/node".to_string());
                    }
                    _ => {}
                }
            }
        }
    }

    for (package, used) in workspace.packages.iter().zip(&used) {
        for dep in &package.declared {
            if !used.contains(dep) && !package.ignore_dependencies.contains(dep) {
                report.unused_dependencies.push(Located {
                    path: package.manifest.clone(),
                    line: manifest_line(&package.manifest, dep),
                    name: dep.clone(),
                });
            }
        }
    }
    for ((path, name), line) in unlisted {
        let package =
            &workspace.packages[workspace.package_of(&path).expect("module in a package")];
        if !package.ignore_dependencies.contains(&name) {
            report
                .unlisted_dependencies
                .push(Located { path, line, name });
        }
    }
}

fn manifest_line(manifest: &Path, dep: &str) -> u32 {
    let needle = format!("\"{dep}\":");
    std::fs::read_to_string(manifest)
        .ok()
        .and_then(|text| {
            text.lines()
                .position(|l| l.trim_start().starts_with(&needle))
        })
        .map_or(1, |i| i as u32 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn write(root: &Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    fn names(items: &[Located]) -> Vec<String> {
        items
            .iter()
            .map(|l| {
                format!(
                    "{}:{}",
                    l.path.file_name().unwrap().to_string_lossy(),
                    l.name
                )
            })
            .collect()
    }

    #[test]
    fn finds_unused_files_exports_and_dependencies() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            &[
                ("package.json", r#"{ "workspaces": ["packages/*"] }"#),
                (
                    "node_modules/typescript/package.json",
                    r#"{ "name": "typescript", "bin": { "tsc": "./bin/tsc", "tsserver": "./bin/tsserver" } }"#,
                ),
                (
                    "packages/lib/package.json",
                    r#"{
                "name": "@x/lib", "main": "build/index.js",
                "scripts": { "build": "tsc" },
                "dependencies": { "luxon": "1", "unused-dep": "1" },
                "devDependencies": { "@types/luxon": "1", "@types/oracledb": "1", "typescript": "5" }
            }"#,
                ),
                (
                    "packages/lib/tsconfig.json",
                    r#"{ "compilerOptions": { "outDir": "build", "rootDir": "src" } }"#,
                ),
                ("packages/lib/build/stale.js", "export const stale = 1;\n"),
                (
                    "packages/lib/src/index.ts",
                    "export * from \"./dates.js\";\nexport { helper, unusedReexport } from \"./helpers.js\";\n",
                ),
                (
                    "packages/lib/src/dates.ts",
                    "import { DateTime } from \"luxon\";\nexport const zone = \"Europe/Copenhagen\";\nexport const today = () => DateTime.now().setZone(zone);\nexport const tomorrow = () => DateTime.now();\n",
                ),
                (
                    "packages/lib/src/helpers.ts",
                    "export function helper() {}\nexport function unusedReexport() {}\n",
                ),
                (
                    "packages/lib/src/orphan.ts",
                    "import { helper } from \"./helpers.js\";\nexport const orphan = helper;\n",
                ),
                (
                    "packages/app/package.json",
                    r#"{
                "name": "app",
                "scripts": { "start": "node --import tsx ./src/main.ts" },
                "dependencies": { "@x/lib": "*", "tsx": "4" }
            }"#,
                ),
                (
                    "packages/app/src/main.ts",
                    "import { today, helper } from \"@x/lib\";\nimport * as fs from \"node:fs\";\nimport { z } from \"zod\";\nimport \"./missing.js\";\nexport const run = () => [today(), helper(), fs, z];\n",
                ),
            ],
        );

        let config = toml::from_str("[package.app]\nentries = [\"src/main.ts\"]\n").unwrap();
        let workspace = Workspace::load(root, &config).unwrap();
        let report = analyze(&workspace).unwrap();

        let unused_files: Vec<_> = report
            .unused_files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(unused_files, ["orphan.ts"]);
        assert_eq!(
            names(&report.unused_exports),
            [
                "dates.ts:tomorrow",
                "helpers.ts:unusedReexport",
                "index.ts:unusedReexport"
            ]
        );
        assert_eq!(
            names(&report.unused_dependencies),
            ["package.json:@types/oracledb", "package.json:unused-dep"]
        );
        assert_eq!(names(&report.unlisted_dependencies), ["main.ts:zod"]);
        assert_eq!(names(&report.unresolved_imports), ["main.ts:./missing.js"]);
    }

    #[test]
    fn tsconfig_paths_resolve_to_modules() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            &[
                ("package.json", r#"{ "workspaces": ["packages/*"] }"#),
                (
                    "tsconfig.base.json",
                    r#"{ "compilerOptions": { "paths": {
                        "@ui/*": ["./packages/ui/dist/*"],
                        "react": ["./node_modules/react/index.d.ts"]
                    } } }"#,
                ),
                ("node_modules/react/index.d.ts", "export {};\n"),
                ("packages/ui/package.json", r#"{ "name": "ui" }"#),
                (
                    "packages/ui/tsconfig.json",
                    r#"{ "compilerOptions": { "outDir": "dist", "rootDir": "src" } }"#,
                ),
                (
                    "packages/ui/src/button.ts",
                    "export const button = 1;\nexport const unused = 1;\n",
                ),
                (
                    "packages/app/package.json",
                    r#"{
                        "name": "app",
                        "main": "src/main.ts",
                        "dependencies": { "react": "19" }
                    }"#,
                ),
                (
                    "packages/app/tsconfig.json",
                    r##"{ "compilerOptions": { "paths": {
                        "config": ["./src/settings.ts"],
                        "util/*": ["./src/missing/*", "./src/util/*"],
                        "#/*": ["./src/*"],
                        "*": ["./src/vendor/*"]
                    } } }"##,
                ),
                (
                    "packages/app/tsconfig.test.json",
                    r#"{ "extends": "../../tsconfig.base.json" }"#,
                ),
                (
                    "packages/app/src/main.ts",
                    "import \"config\";\nimport \"util/a\";\nimport \"#/b\";\nimport \"#/style.css?inline\";\nimport { button } from \"@ui/button\";\nimport \"react\";\nimport \"node:fs\";\nimport \"zod\";\nimport \"#/../src/c.js\";\nbutton;\n",
                ),
                ("packages/app/src/settings.ts", ""),
                ("packages/app/src/util/a.ts", ""),
                ("packages/app/src/b.ts", ""),
                ("packages/app/src/c.ts", ""),
                ("packages/app/src/style.css", ""),
            ],
        );

        let workspace = Workspace::load(root, &Config::default()).unwrap();
        let report = analyze(&workspace).unwrap();

        assert_eq!(report.unused_files, Vec::<PathBuf>::new());
        assert_eq!(names(&report.unused_exports), ["button.ts:unused"]);
        assert_eq!(names(&report.unused_dependencies), Vec::<String>::new());
        assert_eq!(names(&report.unlisted_dependencies), ["main.ts:zod"]);
        assert_eq!(names(&report.unresolved_imports), Vec::<String>::new());
    }

    #[test]
    fn alias_of_a_declared_package_uses_the_package() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            &[
                ("package.json", r#"{ "workspaces": ["packages/*"] }"#),
                ("packages/lib/package.json", r#"{ "name": "@x/lib" }"#),
                (
                    "packages/lib/src/index.ts",
                    "export const used = 1;\nexport const unused = 1;\n",
                ),
                (
                    "packages/app/package.json",
                    r#"{ "name": "app", "main": "src/main.ts", "dependencies": { "@x/lib": "*" } }"#,
                ),
                (
                    "packages/app/tsconfig.json",
                    r#"{ "compilerOptions": { "paths": { "@x/lib": ["../lib/src/index.ts"] } } }"#,
                ),
                (
                    "packages/app/src/main.ts",
                    "import { used } from \"@x/lib\";\nused;\n",
                ),
            ],
        );

        let workspace = Workspace::load(root, &Config::default()).unwrap();
        let report = analyze(&workspace).unwrap();

        assert_eq!(report.unused_files, Vec::<PathBuf>::new());
        assert_eq!(names(&report.unused_exports), ["index.ts:unused"]);
        assert_eq!(names(&report.unused_dependencies), Vec::<String>::new());
        assert_eq!(names(&report.unlisted_dependencies), Vec::<String>::new());
    }

    fn analyze_app(manifest: &str, files: &[(&str, &str)]) -> Report {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            &[
                ("package.json", r#"{ "workspaces": ["app"] }"#),
                ("app/package.json", manifest),
            ],
        );
        write(&root.join("app"), files);
        let config = toml::from_str("[package.app]\nentries = [\"src/main.ts\"]\n").unwrap();
        let workspace = Workspace::load(root, &config).unwrap();
        analyze(&workspace).unwrap()
    }

    #[test]
    fn follows_every_way_of_naming_a_module() {
        let report = analyze_app(
            r#"{
                "name": "app",
                "dependencies": { "cjsdep": "1", "eqdep": "1", "typedep": "1", "refdep": "1" },
                "devDependencies": { "@types/node": "1", "@types/estree": "1", "@types/events": "1", "@types/jest": "1" }
            }"#,
            &[
                (
                    "src/main.ts",
                    r#"/// <reference types="refdep" />
/// <reference types="node" />
/// <reference types="jest" />
/// <reference types="events" />
/// <reference path="globals.ts" />
import e = require("eqdep");
type T = import("typedep").T;
type U = import("./types.js").U;
type N = import("estree").Node;
const c = require("cjsdep");
const r = require("./req.cjs");
const d = require("./data");
new Worker(new URL("./worker.ts", import.meta.url));
new Worker(new URL("bare-worker.js", import.meta.url));
export const z: [T, U, N] = [e, c, r, d];
"#,
                ),
                ("src/globals.ts", "export const g = 1;\n"),
                ("src/types.ts", "export type U = 1;\n"),
                ("src/req.cjs", "exports.a = 1;\n"),
                ("src/data.json", "{}"),
                ("src/worker.ts", "export const w = 1;\n"),
                ("src/bare-worker.ts", "export const b = 1;\n"),
            ],
        );
        assert_eq!(report, Report::default());
    }

    #[test]
    fn urls_need_not_name_a_module() {
        let report = analyze_app(
            r#"{ "name": "app" }"#,
            &[
                (
                    "src/main.ts",
                    r#"new URL(".", import.meta.url);
new URL("./templates", import.meta.url);
new URL("created-later.json", import.meta.url);
new URL("https://example.com/x", import.meta.url);
"#,
                ),
                ("src/index.ts", "export const i = 1;\n"),
                ("src/templates/index.ts", "export const t = 1;\n"),
            ],
        );
        let unused_files: Vec<_> = report
            .unused_files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(unused_files, ["index.ts", "index.ts"]);
        assert_eq!(
            Report {
                unused_files: vec![],
                ..report
            },
            Report::default()
        );
    }

    #[test]
    fn names_missing_targets_once() {
        let report = analyze_app(
            r#"{ "name": "app" }"#,
            &[(
                "src/main.ts",
                r#"/// <reference types="typedep" />
/// <reference path="gone.d.ts" />
import { a } from "dep"; const b = require("dep"); type C = import("dep").C;
import { d } from "./gone.js"; const e = require("./gone.js"); type F = import("./gone.js").F;
export type T = import("typedep").T;
"#,
            )],
        );
        assert_eq!(
            names(&report.unlisted_dependencies),
            ["main.ts:typedep", "main.ts:dep"]
        );
        assert_eq!(
            names(&report.unresolved_imports),
            ["main.ts:./gone.d.ts", "main.ts:./gone.js"]
        );
    }

    #[test]
    fn peer_and_optional_dependencies_are_listed_but_never_unused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            &[
                ("package.json", r#"{ "workspaces": ["lib"] }"#),
                (
                    "lib/package.json",
                    r#"{
                "name": "lib", "main": "index.ts",
                "peerDependencies": { "react": "19", "idle-peer": "1", "idle-both": "1" },
                "optionalDependencies": { "fsevents": "2", "idle-optional": "1" },
                "devDependencies": { "idle-both": "1" }
            }"#,
                ),
                (
                    "lib/index.ts",
                    "import \"react\";\nimport \"fsevents\";\nimport \"zod\";\n",
                ),
            ],
        );

        let workspace = Workspace::load(root, &Config::default()).unwrap();
        let report = analyze(&workspace).unwrap();

        assert_eq!(names(&report.unlisted_dependencies), ["index.ts:zod"]);
        assert_eq!(
            names(&report.unused_dependencies),
            ["package.json:idle-both"]
        );
    }

    #[test]
    fn only_node_prefixed_specifiers_are_builtins() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            &[
                ("package.json", r#"{ "workspaces": ["browser", "server"] }"#),
                (
                    "browser/package.json",
                    r#"{
                "name": "browser", "main": "index.ts",
                "dependencies": { "events": "3" },
                "devDependencies": { "@types/node": "24" }
            }"#,
                ),
                (
                    "browser/index.ts",
                    "import \"events\";\nimport \"fs/promises\";\nimport \"virtual:pwa\";\nimport \"https://example.com/x.js\";\nimport \"data:text/javascript,0\";\n",
                ),
                (
                    "server/package.json",
                    r#"{
                "name": "server", "main": "index.ts",
                "devDependencies": { "@types/node": "24" }
            }"#,
                ),
                ("server/index.ts", "import \"node:fs\";\n"),
            ],
        );

        let workspace = Workspace::load(root, &Config::default()).unwrap();
        let report = analyze(&workspace).unwrap();

        assert_eq!(names(&report.unlisted_dependencies), ["index.ts:fs"]);
        assert_eq!(
            names(&report.unused_dependencies),
            ["package.json:@types/node"]
        );
        assert!(
            report.unused_dependencies[0]
                .path
                .ends_with("browser/package.json")
        );
        assert!(report.unresolved_imports.is_empty());
    }

    #[test]
    fn nested_package_owns_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            &[
                ("package.json", r#"{ "workspaces": ["packages/**"] }"#),
                (
                    "packages/outer/package.json",
                    r#"{
                "name": "outer", "main": "index.ts",
                "dependencies": { "zod": "4", "tailwindcss": "4" }
            }"#,
                ),
                ("packages/outer/index.ts", "export {};\n"),
                (
                    "packages/outer/inner/package.json",
                    r#"{
                "name": "inner", "main": "index.ts",
                "dependencies": { "zod": "4", "tailwindcss": "4" }
            }"#,
                ),
                ("packages/outer/inner/index.ts", "import \"zod\";\n"),
                (
                    "packages/outer/inner/style.css",
                    "@import \"tailwindcss\";\n",
                ),
            ],
        );

        let workspace = Workspace::load(root, &Config::default()).unwrap();
        let files: Vec<_> = workspace
            .packages
            .iter()
            .map(|p| (p.name.as_str(), p.files.clone()))
            .collect();
        let outer = workspace.root.join("packages/outer");
        assert_eq!(
            files,
            [
                ("outer", vec![outer.join("index.ts")]),
                ("inner", vec![outer.join("inner/index.ts")]),
            ]
        );

        let report = analyze(&workspace).unwrap();
        assert!(report.unused_files.is_empty());
        assert!(report.unlisted_dependencies.is_empty());
        assert_eq!(
            names(&report.unused_dependencies),
            ["package.json:tailwindcss", "package.json:zod"]
        );
        assert!(
            report
                .unused_dependencies
                .iter()
                .all(|d| d.path == outer.join("package.json"))
        );
    }

    #[test]
    fn scripts_name_dependencies_but_not_entry_points() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            &[
                ("package.json", r#"{ "workspaces": ["app"] }"#),
                (
                    "app/package.json",
                    r#"{
                "name": "app", "main": "dist/index.js",
                "scripts": {
                    "build": "rm -rf dist && tsc",
                    "lint": "eslint src",
                    "start": "node --import tsx ./src/main.ts"
                },
                "devDependencies": { "eslint": "9", "tsx": "4" }
            }"#,
                ),
                (
                    "app/tsconfig.json",
                    r#"{ "compilerOptions": { "outDir": "dist", "rootDir": "src" } }"#,
                ),
                ("app/src/index.ts", "export const unused = 1;\n"),
                ("app/src/main.ts", "console.log(1);\n"),
            ],
        );

        let workspace = Workspace::load(root, &Config::default()).unwrap();
        let report = analyze(&workspace).unwrap();

        assert_eq!(
            report.unused_files,
            [workspace.root.join("app/src/main.ts")]
        );
        assert_eq!(names(&report.unused_exports), ["index.ts:unused"]);
        assert!(report.unused_dependencies.is_empty());
    }

    #[test]
    fn type_imports_follow_the_imports_field() {
        let report = analyze_app(
            r##"{
                "name": "app",
                "dependencies": { "dep": "1" },
                "imports": { "#types": "./src/types.ts", "#dep": "dep", "#zod": "zod" }
            }"##,
            &[
                (
                    "src/main.ts",
                    r##"export type A = import("#types").A;
export type D = import("#dep").D;
export type Z = import("#zod").Z;
export type N = import("#nope").N;
"##,
                ),
                ("src/types.ts", "export type A = 1;\n"),
            ],
        );
        assert_eq!(names(&report.unlisted_dependencies), ["main.ts:zod"]);
        assert_eq!(names(&report.unresolved_imports), ["main.ts:#nope"]);
        assert!(report.unused_files.is_empty());
        assert!(report.unused_dependencies.is_empty());
    }
}
