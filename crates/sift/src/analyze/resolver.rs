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

/// What a specifier can stand for. Conditions in `exports` and `imports` can
/// name several modules and packages; which apply depends on the tool that loads
/// the importing module.
#[derive(Debug)]
pub struct Targets(Vec<Target>);

#[derive(Debug)]
pub enum Target {
    /// A relative path, an alias or a path in `imports`.
    Path(Location),
    /// A bare specifier. `location` is `None` for a package outside the workspace.
    Package {
        name: String,
        location: Option<Location>,
    },
    /// A Node.js module, named with the `node:` prefix.
    Builtin,
    /// Any other URL-like specifier (`virtual:`, `data:`, `https:`).
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    Module(usize),
    /// An existing file that isn't a module of the workspace.
    File,
    Missing,
}

impl Targets {
    pub fn iter(&self) -> impl Iterator<Item = &Target> {
        self.0.iter()
    }

    pub fn modules(&self) -> impl Iterator<Item = usize> {
        self.0.iter().filter_map(|t| match t.location()? {
            Location::Module(m) => Some(m),
            Location::File | Location::Missing => None,
        })
    }

    pub fn is_unresolved(&self) -> bool {
        self.0
            .iter()
            .all(|t| t.location() == Some(Location::Missing))
    }
}

impl From<Target> for Targets {
    fn from(target: Target) -> Self {
        Self(vec![target])
    }
}

impl Target {
    fn location(&self) -> Option<Location> {
        match self {
            Self::Path(location) => Some(*location),
            Self::Package { location, .. } => *location,
            Self::Builtin | Self::External => None,
        }
    }
}

/// Resolves the specifiers of a workspace's modules, which it numbers in the
/// order of their paths.
pub struct Resolver<'a> {
    workspace: &'a Workspace,
    paths: Vec<PathBuf>,
    /// `paths`, to look files up in.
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
            paths: files.iter().cloned().collect(),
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

    /// Every module of the workspace, reachable or not; its index is its id.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn ids(
        &self,
        files: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> impl Iterator<Item = usize> {
        files
            .into_iter()
            .filter_map(|f| self.ids.get(f.as_ref()).copied())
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
        self.ids.get(&file).copied()
    }

    /// Where the modules `paths` name in `package` are, or whether there is any
    /// other file they name.
    fn locate(&self, package: &Package, paths: &[String]) -> Vec<Location> {
        let modules = package.find_modules(paths, &self.files);
        if !modules.is_empty() {
            return modules
                .iter()
                .map(|m| Location::Module(self.ids[m]))
                .collect();
        }
        vec![if package.has_file(paths) {
            Location::File
        } else {
            Location::Missing
        }]
    }

    pub fn resolve(&self, from: &Path, specifier: &str) -> Targets {
        if let Some(target) = self.resolve_alias(from, specifier) {
            return target.into();
        }
        let specifier = without_query(specifier);
        if specifier.starts_with("node:") {
            return Target::Builtin.into();
        }
        if specifier.starts_with('.') || specifier.starts_with('/') {
            let base = normalize(&from.parent().unwrap_or(Path::new("")).join(specifier));
            let location = match resolve_file(&base, &self.files) {
                Some(path) => Location::Module(self.ids[&path]),
                None if is_asset(&base) => Location::File,
                None => Location::Missing,
            };
            return Target::Path(location).into();
        }
        if specifier.starts_with('#') {
            return self.resolve_subpath_import(from, specifier);
        }
        if !is_bare(specifier) {
            return Target::External.into();
        }
        let name = package_name(specifier);
        let package = |location| Target::Package {
            name: name.to_string(),
            location,
        };
        let Some(member) = self.packages_by_name.get(name) else {
            return package(None).into();
        };
        let subpath = format!(".{}", &specifier[name.len()..]);
        let paths = member.targets(&subpath, &self.files);
        let locations = self.locate(member, &paths);
        Targets(locations.into_iter().map(|l| package(Some(l))).collect())
    }

    /// Resolves a specifier through the `paths` of the importing package's tsconfig
    /// files. Which config covers a module is unknown, so each is tried in turn.
    fn resolve_alias(&self, from: &Path, specifier: &str) -> Option<Target> {
        if specifier.starts_with('.') {
            return None;
        }
        let specifier = without_query(specifier);
        let package = &self.workspace.packages[self.package_of(from)?];
        let location = package
            .paths
            .iter()
            .flat_map(|paths| paths.candidates(specifier))
            // An alias into `node_modules` only picks a dependency's types.
            .filter(|path| !path.components().any(|c| c.as_os_str() == "node_modules"))
            .find_map(|path| match self.module_at(&path) {
                Some(module) => Some(Location::Module(module)),
                None => path.is_file().then_some(Location::File),
            })?;
        let name = package_name(specifier);
        if package.declared.contains(name) {
            // The alias only redirects type checking; at run time the import still
            // loads the declared package.
            return Some(Target::Package {
                name: name.to_string(),
                location: Some(location),
            });
        }
        Some(Target::Path(location))
    }

    /// The modules a relative URL names, if any. A URL of a directory means the
    /// directory itself, not its index module.
    pub fn resolve_url(&self, from: &Path, url: &str) -> Vec<usize> {
        let path = url.split(['?', '#']).next().unwrap_or(url);
        if from.parent().is_some_and(|dir| dir.join(path).is_dir()) {
            return vec![];
        }
        self.resolve(from, url).modules().collect()
    }

    /// `#name`, through the `imports` of the package `from` is in.
    fn resolve_subpath_import(&self, from: &Path, specifier: &str) -> Targets {
        let Some(package) = self.package_of(from).map(|p| &self.workspace.packages[p]) else {
            return Target::Path(Location::Missing).into();
        };
        let (paths, specifiers): (Vec<String>, Vec<String>) = package
            .imports
            .targets(specifier)
            .into_iter()
            .partition(|t| t.starts_with('.'));
        let own = self.locate(package, &paths).into_iter().map(Target::Path);
        let others = specifiers
            .iter()
            // A target can't be another subpath import.
            .filter(|s| !s.starts_with('#'))
            .flat_map(|s| self.resolve(from, s).0);
        Targets(own.chain(others).collect())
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
