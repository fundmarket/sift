mod resolver;

use self::resolver::Resolver;
use self::resolver::Target;
use crate::parse::Binding;
use crate::parse::ModuleFacts;
use crate::parse::parse_file;
use crate::specifier::package_name;
use crate::specifier::types_package;
use crate::workspace::Package;
use crate::workspace::Workspace;
use crate::workspace::is_declaration;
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
    let resolver = Resolver::new(workspace);

    let mut modules = Vec::new();
    for path in resolver.files() {
        let facts = parse_file(path)?;
        let package = resolver.package_of(path).expect("files come from packages");
        modules.push(Module {
            path: path.to_path_buf(),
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
            .map(|s| (s.to_string(), resolver.resolve(&module.path, s)))
            .collect();
        module.type_targets = module
            .facts
            .type_requests
            .iter()
            .map(|r| match package_name(&r.specifier) {
                // `types="node"` names `@types/node`, not the npm package `node`.
                "node" => Target::Builtin,
                _ => resolver.resolve(&module.path, &r.specifier),
            })
            .collect();
        module.url_targets = module
            .facts
            .urls
            .iter()
            .filter_map(|url| resolver.resolve_url(&module.path, url))
            .collect();
    }

    let run_entries: HashSet<usize> = workspace
        .packages
        .iter()
        .flat_map(|p| &p.run_entries)
        .filter_map(|p| resolver.id(p))
        .collect();
    let roots = workspace
        .packages
        .iter()
        .flat_map(Package::public_entries)
        .filter_map(|p| resolver.id(&p))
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
            let package = &workspace.packages[module.package];
            if !is_declaration(&module.path) && !package.is_hidden(&module.path) {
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

    dependencies(workspace, &resolver, &modules, &reachable, &mut report);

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
    resolver: &Resolver<'_>,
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
        let package = &workspace.packages[resolver.package_of(&path).expect("module in a package")];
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
mod tests;
