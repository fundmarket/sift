mod resolver;

use self::resolver::Resolver;
use self::resolver::Target;
use self::resolver::Targets;
use crate::manifest::dependency_lines;
use crate::parse::Binding;
use crate::parse::ModuleFacts;
use crate::parse::Request;
use crate::parse::parse_file;
use crate::specifier::package_name;
use crate::specifier::types_package;
use crate::workspace::Workspace;
use crate::workspace::is_declaration;
use anyhow::Context;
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

    /// Orders the findings, and leaves one for each unused name of a module and
    /// each unresolved specifier on a line.
    fn sort(&mut self) {
        self.unused_files.sort();
        self.unused_exports.sort();
        let mut seen = HashSet::new();
        self.unused_exports
            .retain(|e| seen.insert((e.path.clone(), e.name.clone())));
        self.unused_dependencies.sort();
        self.unlisted_dependencies.sort();
        self.unresolved_imports.sort();
        self.unresolved_imports.dedup();
    }
}

struct Module {
    path: PathBuf,
    package: usize,
    facts: ModuleFacts,
    targets: HashMap<String, Targets>,
    /// In the order of `facts.type_requests`.
    type_targets: Vec<Targets>,
    url_targets: Vec<usize>,
}

impl Module {
    fn load(resolver: &Resolver<'_>, path: &Path) -> anyhow::Result<Self> {
        let facts = parse_file(path)?;
        let targets = facts
            .requests
            .iter()
            .map(|r| r.specifier.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|s| (s.to_string(), resolver.resolve(path, s)))
            .collect();
        let type_targets = facts
            .type_requests
            .iter()
            .map(|r| match package_name(&r.specifier) {
                // `types="node"` names `@types/node`, not the npm package `node`.
                "node" => Target::Builtin.into(),
                _ => resolver.resolve(path, &r.specifier),
            })
            .collect();
        let url_targets = facts
            .urls
            .iter()
            .flat_map(|url| resolver.resolve_url(path, url))
            .collect();
        Ok(Self {
            path: path.to_path_buf(),
            package: resolver.package_of(path).expect("files come from packages"),
            facts,
            targets,
            type_targets,
            url_targets,
        })
    }

    /// The modules `specifier`, one of `facts.requests`, can load.
    fn modules(&self, specifier: &str) -> impl Iterator<Item = usize> {
        self.targets
            .get(specifier)
            .into_iter()
            .flat_map(Targets::modules)
    }

    /// The modules every export but the default is re-exported from.
    fn stars(&self) -> impl Iterator<Item = usize> {
        self.facts.stars.iter().flat_map(|s| self.modules(s))
    }

    /// `facts.requests`, each with what it resolves to.
    fn requests(&self) -> impl Iterator<Item = (&Request, &Targets)> {
        self.facts
            .requests
            .iter()
            .filter_map(|r| Some((r, self.targets.get(&r.specifier)?)))
    }

    /// `facts.type_requests`, each with what it resolves to.
    fn type_requests(&self) -> impl Iterator<Item = (&Request, &Targets)> {
        self.facts.type_requests.iter().zip(&self.type_targets)
    }

    /// Modules named for their types or by URL, any of whose exports may be used.
    fn referenced(&self) -> impl Iterator<Item = usize> {
        self.type_targets
            .iter()
            .flat_map(Targets::modules)
            .chain(self.url_targets.iter().copied())
    }
}

pub fn analyze(workspace: &Workspace) -> anyhow::Result<Report> {
    let resolver = Resolver::new(workspace);
    let modules = resolver
        .files()
        .map(|path| Module::load(&resolver, path))
        .collect::<anyhow::Result<Vec<_>>>()?;

    let packages = &workspace.packages;
    let run_entries: BTreeSet<usize> = packages
        .iter()
        .flat_map(|p| resolver.ids(&p.run_entries))
        .collect();
    let public_entries: BTreeSet<usize> = packages
        .iter()
        .flat_map(|p| resolver.ids(p.public_entries()))
        .collect();
    let reachable = reachable(&modules, public_entries.union(&run_entries).copied());
    let marker = Marker::mark_uses(&modules, &reachable);

    let mut report = Report::default();
    report_files(workspace, &modules, &reachable, &mut report);
    for &m in &reachable {
        report_unresolved_imports(&modules[m], &mut report);
        if !run_entries.contains(&m) {
            report_exports(m, &marker, &mut report);
        }
    }
    report_dependencies(workspace, &resolver, &modules, &reachable, &mut report)?;
    report.sort();
    Ok(report)
}

fn reachable(modules: &[Module], roots: impl Iterator<Item = usize>) -> HashSet<usize> {
    let mut seen = HashSet::new();
    let mut queue: VecDeque<usize> = roots.collect();
    while let Some(m) = queue.pop_front() {
        if !seen.insert(m) {
            continue;
        }
        queue.extend(modules[m].targets.values().flat_map(Targets::modules));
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

impl<'a> Marker<'a> {
    /// Marks every use in the reachable modules.
    fn mark_uses(modules: &'a [Module], reachable: &HashSet<usize>) -> Self {
        let mut marker = Self {
            modules,
            used: HashSet::new(),
            all: HashSet::new(),
        };
        for &m in reachable {
            let module = &modules[m];
            for u in &module.facts.uses {
                for target in module.modules(&u.specifier) {
                    marker.mark_binding(target, &u.binding);
                }
            }
            for target in module.referenced() {
                marker.mark_all(target);
            }
        }
        marker
    }

    fn mark_binding(&mut self, m: usize, binding: &Binding) {
        match binding {
            Binding::Named(name) => self.mark(m, name),
            Binding::All => self.mark_all(m),
        }
    }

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
            for target in module.modules(&r.specifier) {
                self.mark_binding(target, &r.binding);
            }
            return;
        }
        if name != "default" {
            for target in module.stars() {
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
        for target in module.stars() {
            self.mark_all(target);
        }
    }
}

fn report_files(
    workspace: &Workspace,
    modules: &[Module],
    reachable: &HashSet<usize>,
    report: &mut Report,
) {
    for (m, module) in modules.iter().enumerate() {
        let package = &workspace.packages[module.package];
        if !reachable.contains(&m)
            && !is_declaration(&module.path)
            && !package.is_hidden(&module.path)
        {
            report.unused_files.push(module.path.clone());
        }
    }
}

fn report_unresolved_imports(module: &Module, report: &mut Report) {
    for (r, targets) in module.requests().chain(module.type_requests()) {
        if targets.is_unresolved() {
            report.unresolved_imports.push(Located {
                path: module.path.clone(),
                line: r.line,
                name: r.specifier.clone(),
            });
        }
    }
}

fn report_exports(m: usize, marker: &Marker<'_>, report: &mut Report) {
    if marker.all.contains(&m) {
        return;
    }
    let module = &marker.modules[m];
    let unused = module
        .facts
        .exports
        .iter()
        .filter(|e| !e.used_in_file)
        .map(|e| (e.line, &e.name))
        .chain(module.facts.reexports.iter().map(|r| (r.line, &r.name)))
        .filter(|(_, name)| !marker.used.contains(&(m, (*name).clone())));
    for (line, name) in unused {
        report.unused_exports.push(Located {
            path: module.path.clone(),
            line,
            name: name.clone(),
        });
    }
}

fn report_dependencies(
    workspace: &Workspace,
    resolver: &Resolver<'_>,
    modules: &[Module],
    reachable: &HashSet<usize>,
    report: &mut Report,
) -> anyhow::Result<()> {
    let mut used: Vec<BTreeSet<String>> = workspace
        .packages
        .iter()
        .map(|p| p.implicit_uses.clone())
        .collect();
    let mut unlisted: BTreeMap<(PathBuf, String), u32> = BTreeMap::new();

    for &m in reachable {
        let module = &modules[m];
        let package = &workspace.packages[module.package];
        let used = &mut used[module.package];
        let requests = module.requests().map(|(r, targets)| (r, targets, false));
        let type_requests = module
            .type_requests()
            .map(|(r, targets)| (r, targets, true));
        for (r, targets, types_suffice) in requests.chain(type_requests) {
            for target in targets.iter() {
                match target {
                    Target::Package { name, .. } => {
                        let types = types_package(name);
                        let is_declared = package.allowed.contains(name)
                            || (types_suffice && package.allowed.contains(&types));
                        if name != &package.name && !is_declared {
                            unlisted
                                .entry((module.path.clone(), name.clone()))
                                .or_insert(r.line);
                        }
                        used.insert(name.clone());
                        used.insert(types);
                    }
                    Target::Builtin => {
                        used.insert("@types/node".to_string());
                    }
                    Target::Path(_) | Target::External => {}
                }
            }
        }
    }

    for (package, used) in workspace.packages.iter().zip(&used) {
        let unused: Vec<&String> = package
            .declared
            .iter()
            .filter(|dep| !used.contains(*dep) && !package.ignore_dependencies.contains(*dep))
            .collect();
        if unused.is_empty() {
            continue;
        }
        let text = std::fs::read_to_string(&package.manifest)
            .with_context(|| format!("reading {}", package.manifest.display()))?;
        let lines = dependency_lines(&text);
        for dep in unused {
            report.unused_dependencies.push(Located {
                path: package.manifest.clone(),
                line: lines.get(dep).copied().unwrap_or(1),
                name: dep.clone(),
            });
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
    Ok(())
}

#[cfg(test)]
mod tests;
