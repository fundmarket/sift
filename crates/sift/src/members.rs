use anyhow::Context;
use globset::GlobBuilder;
use globset::GlobSet;
use globset::GlobSetBuilder;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::Path;
use std::path::PathBuf;

/// The directories the `workspaces` patterns select, sorted. Like npm, this
/// disregards `.gitignore`, skips `node_modules`, and lets wildcards match
/// hidden directories only where the pattern spells out the dot.
pub fn package_dirs(root: &Path, patterns: &[&str]) -> anyhow::Result<BTreeSet<PathBuf>> {
    let patterns = Patterns::new(patterns)?;
    let mut dirs = BTreeSet::new();
    if patterns.root {
        dirs.insert(root.to_path_buf());
    }

    let walk_root = root.to_path_buf();
    let descend = patterns.descend;
    let hidden = patterns.hidden;
    let walker = ignore::WalkBuilder::new(root)
        .standard_filters(false)
        .filter_entry(move |entry| {
            let Ok(relative) = entry.path().strip_prefix(&walk_root) else {
                return false;
            };
            entry.depth() == 0
                || (!entry.file_type().is_some_and(|t| t.is_file())
                    && !is_skipped(entry.file_name(), &hidden)
                    && descend.is_match(relative))
        })
        .build();
    // A directory that cannot be read holds no package npm could load either.
    for entry in walker.filter_map(Result::ok).filter(|e| e.depth() > 0) {
        let dir = entry.path();
        let manifest = dir.join("package.json");
        let relative = manifest.strip_prefix(root).unwrap_or(&manifest);
        if patterns.positive.is_match(relative)
            && !patterns.negative.is_match(relative)
            && manifest.is_file()
        {
            // A symlink beside the directory it points at is the same package.
            let dir = dir
                .canonicalize()
                .with_context(|| format!("resolving {}", dir.display()))?;
            dirs.insert(dir);
        }
    }
    Ok(dirs)
}

fn is_skipped(name: &OsStr, hidden: &GlobSet) -> bool {
    name == "node_modules"
        || name == ".git"
        || (name.as_encoded_bytes().starts_with(b".") && !hidden.is_match(name))
}

struct Patterns {
    /// Whether the workspace root is itself listed as a package.
    root: bool,
    /// These two match the path of a package's manifest, so that a trailing
    /// `/**` also covers the directory it follows.
    positive: GlobSet,
    negative: GlobSet,
    /// Matches every directory on the way to a possible match.
    descend: GlobSet,
    /// Matches the names of hidden directories the patterns ask for.
    hidden: GlobSet,
}

impl Patterns {
    fn new(patterns: &[&str]) -> anyhow::Result<Self> {
        let mut root = false;
        let mut positive = GlobSetBuilder::new();
        let mut negative = GlobSetBuilder::new();
        let mut descend = GlobSetBuilder::new();
        let mut hidden = GlobSetBuilder::new();
        for pattern in patterns {
            let (set, path) = match pattern.strip_prefix('!') {
                Some(path) => (&mut negative, path),
                None => (&mut positive, *pattern),
            };
            let components: Vec<&str> = path
                .split('/')
                .filter(|c| !c.is_empty() && *c != ".")
                .collect();
            let is_negative = pattern.starts_with('!');
            if components.is_empty() {
                root |= !is_negative;
                continue;
            }
            add(set, &format!("{}/package.json", components.join("/")))?;
            if is_negative {
                continue;
            }

            let mut prefix = String::new();
            for component in components {
                // Any depth can match from here on. Braces and brackets may
                // span a `/`, so they cannot be split into components.
                if component.contains("**") || component.contains(['{', '[']) {
                    add(&mut descend, &format!("{prefix}**"))?;
                    break;
                }
                add(&mut descend, &format!("{prefix}{component}"))?;
                prefix = format!("{prefix}{component}/");
            }
            for component in path.split('/').filter(|c| c.starts_with('.')) {
                add(&mut hidden, component)?;
            }
        }
        Ok(Self {
            root,
            positive: positive.build()?,
            negative: negative.build()?,
            descend: descend.build()?,
            hidden: hidden.build()?,
        })
    }
}

fn add(set: &mut GlobSetBuilder, pattern: &str) -> anyhow::Result<()> {
    let glob = GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .context("invalid \"workspaces\" pattern")?;
    set.add(glob);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The directories `patterns` select among `dirs`, which each get a manifest.
    fn select(dirs: &[&str], patterns: &[&str]) -> Vec<String> {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for dir in dirs {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("package.json"), "{}").unwrap();
        }
        package_dirs(&root, patterns)
            .unwrap()
            .iter()
            .map(|d| {
                let relative = d.strip_prefix(&root).unwrap();
                relative.to_str().unwrap().replace('\\', "/")
            })
            .collect()
    }

    #[test]
    fn single_star_stays_within_a_directory() {
        let dirs = ["packages/b", "packages/a", "packages/a/nested", "other"];
        for pattern in ["packages/*", "packages/*/", "./packages/*", "/packages/*"] {
            assert_eq!(select(&dirs, &[pattern]), ["packages/a", "packages/b"]);
        }
    }

    #[test]
    fn double_star_matches_any_depth() {
        let dirs = ["packages/a", "packages/a/nested", "packages/x/y/z", "other"];
        assert_eq!(
            select(&dirs, &["packages/**"]),
            ["packages/a", "packages/a/nested", "packages/x/y/z"]
        );
        assert_eq!(select(&["", "a", "b/c"], &["**"]), ["a", "b/c"]);
    }

    #[test]
    fn wildcards_in_the_middle_and_within_a_name() {
        let dirs = [
            "apps/one/packages/a",
            "apps/two/packages/b",
            "apps/two",
            "packages/mail-service",
            "packages/mail",
        ];
        assert_eq!(
            select(&dirs, &["apps/*/packages/*"]),
            ["apps/one/packages/a", "apps/two/packages/b"]
        );
        assert_eq!(
            select(&dirs, &["packages/*-service"]),
            ["packages/mail-service"]
        );
        assert_eq!(
            select(&dirs, &["{apps/two,packages/mail}"]),
            ["apps/two", "packages/mail"]
        );
    }

    #[test]
    fn negated_patterns_apply_regardless_of_position() {
        let dirs = ["packages/a", "packages/legacy", "packages/legacy/sub"];
        for patterns in [
            ["packages/**", "!packages/legacy"],
            ["!./packages/legacy/", "packages/**"],
        ] {
            assert_eq!(
                select(&dirs, &patterns),
                ["packages/a", "packages/legacy/sub"]
            );
        }
        assert_eq!(
            select(&dirs, &["packages/**", "!packages/legacy/**"]),
            ["packages/a"]
        );
    }

    #[test]
    fn literal_directories_and_overlaps() {
        let dirs = ["", "tool", "packages/a"];
        assert_eq!(
            select(&dirs, &["tool/", "packages/a", "packages/*", "missing"]),
            ["packages/a", "tool"]
        );
        assert_eq!(select(&dirs, &["."]), [""]);
    }

    #[test]
    fn dependencies_and_hidden_directories() {
        let dirs = [
            "a",
            "a/node_modules/dep",
            ".cache/b",
            ".git/c",
            ".github/actions/d",
        ];
        assert_eq!(select(&dirs, &["**"]), ["a"]);
        assert_eq!(
            select(&dirs, &["**", ".github/actions/*"]),
            [".github/actions/d", "a"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_a_package_is_that_package() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("packages/a")).unwrap();
        std::fs::write(root.join("packages/a/package.json"), "{}").unwrap();
        std::os::unix::fs::symlink(root.join("packages/a"), root.join("packages/z")).unwrap();

        let dirs = package_dirs(&root, &["packages/*"]).unwrap();
        assert_eq!(
            dirs.into_iter().collect::<Vec<_>>(),
            [root.join("packages/a")]
        );
    }

    #[test]
    fn invalid_pattern_is_an_error() {
        assert!(package_dirs(Path::new("."), &["packages/{a"]).is_err());
    }
}
