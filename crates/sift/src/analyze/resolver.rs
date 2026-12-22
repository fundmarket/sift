use crate::resolve::names_file;
use crate::resolve::normalize;
use crate::resolve::resolve_file;
use crate::resolve::source_for_output;
use crate::specifier::is_bare;
use crate::specifier::package_name;
use crate::workspace::Package;
use crate::workspace::Workspace;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum Target {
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
    pub fn module(&self) -> Option<usize> {
        match self {
            Self::Conditional(targets) => targets.iter().find_map(Self::module),
            Self::Module(m)
            | Self::Package {
                module: Some(m), ..
            } => Some(*m),
            _ => None,
        }
    }

    pub fn is_unresolved(&self) -> bool {
        match self {
            Self::Conditional(targets) => targets.iter().all(Self::is_unresolved),
            Self::Package { unresolved, .. } => *unresolved,
            Self::Unresolved => true,
            _ => false,
        }
    }

    pub fn alternatives(&self) -> &[Self] {
        match self {
            Self::Conditional(targets) => targets,
            target => std::slice::from_ref(target),
        }
    }
}

/// Resolves the specifiers of a workspace's modules, which it numbers in the
/// order of their paths.
pub struct Resolver<'a> {
    workspace: &'a Workspace,
    files: BTreeSet<PathBuf>,
    ids: HashMap<PathBuf, usize>,
    packages_by_name: HashMap<&'a str, &'a Package>,
    packages_by_dir: HashMap<&'a Path, usize>,
}

impl<'a> Resolver<'a> {
    pub fn new(workspace: &'a Workspace) -> Self {
        let packages = &workspace.packages;
        let files: BTreeSet<PathBuf> = packages
            .iter()
            .flat_map(|p| p.files.iter().cloned())
            .collect();
        let ids = files
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, p)| (p, i))
            .collect();
        Self {
            workspace,
            files,
            ids,
            // Reversed, so that the first of several packages with a name wins.
            packages_by_name: packages
                .iter()
                .rev()
                .map(|p| (p.name.as_str(), p))
                .collect(),
            packages_by_dir: packages
                .iter()
                .enumerate()
                .map(|(i, p)| (p.dir.as_path(), i))
                .collect(),
        }
    }

    /// Every module of the workspace, in the order of their ids.
    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(PathBuf::as_path)
    }

    pub fn id(&self, file: &Path) -> Option<usize> {
        self.ids.get(file).copied()
    }

    /// The innermost package holding `file`.
    pub fn package_of(&self, file: &Path) -> Option<usize> {
        file.ancestors()
            .find_map(|dir| self.packages_by_dir.get(dir).copied())
    }

    /// The module at an absolute path, which may lie in compiled output.
    fn module_at(&self, path: &Path) -> Option<usize> {
        let package = &self.workspace.packages[self.package_of(path)?];
        let file = source_for_output(&package.dir, path.to_str()?, &package.outputs, &self.files)?;
        self.id(&file)
    }

    pub fn resolve(&self, from: &Path, specifier: &str) -> Target {
        if let Some(target) = self.resolve_alias(from, specifier) {
            return target;
        }
        let specifier = without_query(specifier);
        if specifier.starts_with("node:") {
            return Target::Builtin;
        }
        if specifier.starts_with('.') || specifier.starts_with('/') {
            let base = normalize(&from.parent().unwrap_or(Path::new("")).join(specifier));
            return match resolve_file(&base, &self.files) {
                Some(path) => Target::Module(self.ids[&path]),
                None if is_asset(&base) => Target::Asset,
                None => Target::Unresolved,
            };
        }
        if specifier.starts_with('#') {
            return self.resolve_subpath_import(from, specifier);
        }
        if !is_bare(specifier) {
            return Target::External;
        }
        let name = package_name(specifier);
        let (module, unresolved) = match self.packages_by_name.get(name) {
            Some(package) => {
                let targets = package.targets(&format!(".{}", &specifier[name.len()..]));
                let module = package.find_module(&targets, &self.files);
                let unresolved = module.is_none() && !package.has_file(&targets);
                (module, unresolved)
            }
            None => (None, false),
        };
        Target::Package {
            name: name.to_string(),
            module: module.map(|p| self.ids[&p]),
            unresolved,
        }
    }

    /// Resolves a specifier through the `paths` of the importing package's tsconfig
    /// files. Which config covers a module is unknown, so each is tried in turn.
    fn resolve_alias(&self, from: &Path, specifier: &str) -> Option<Target> {
        if specifier.starts_with('.') {
            return None;
        }
        let specifier = without_query(specifier);
        let package = &self.workspace.packages[self.package_of(from)?];
        let target = package
            .paths
            .iter()
            .flat_map(|paths| paths.candidates(specifier))
            // An alias into `node_modules` only picks a dependency's types.
            .filter(|path| !path.components().any(|c| c.as_os_str() == "node_modules"))
            .find_map(|path| match self.module_at(&path) {
                Some(module) => Some(Target::Module(module)),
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

    /// The module a relative URL names, if any. A URL of a directory means the
    /// directory itself, not its index module.
    pub fn resolve_url(&self, from: &Path, url: &str) -> Option<usize> {
        let path = url.split(['?', '#']).next().unwrap_or(url);
        if from.parent()?.join(path).is_dir() {
            return None;
        }
        self.resolve(from, url).module()
    }

    /// `#name`, through the `imports` of the package `from` is in.
    fn resolve_subpath_import(&self, from: &Path, specifier: &str) -> Target {
        let Some(package) = self.package_of(from).map(|p| &self.workspace.packages[p]) else {
            return Target::Unresolved;
        };
        let (paths, specifiers): (Vec<String>, Vec<String>) = package
            .imports
            .targets(specifier)
            .into_iter()
            .partition(|t| t.starts_with('.'));
        let own = match package.find_module(&paths, &self.files) {
            Some(path) => Target::Module(self.ids[&path]),
            None if package.has_file(&paths) => Target::Asset,
            None => Target::Unresolved,
        };
        let others = specifiers
            .iter()
            // A target can't be another subpath import.
            .filter(|s| !s.starts_with('#'))
            .map(|s| self.resolve(from, s));
        Target::Conditional(std::iter::once(own).chain(others).collect())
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

/// A file that exists but isn't a module of the workspace. A directory with a
/// manifest counts for relative paths only: every package has one at its root,
/// which says nothing about whether the package can be imported.
fn is_asset(base: &Path) -> bool {
    names_file(base) || base.join("package.json").is_file()
}
