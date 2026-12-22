use anyhow::Context;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

/// `sift.toml` at the workspace root. Everything here covers what the
/// manifests cannot tell: entry points run by deploys, and packages loaded
/// without an import.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, rename = "package")]
    pub packages: BTreeMap<String, PackageConfig>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct PackageConfig {
    /// Modules run directly but not named in `scripts`, relative to the package.
    #[serde(default)]
    pub entries: Vec<String>,
    #[serde(default)]
    pub ignore_dependencies: Vec<String>,
}

impl Config {
    /// The config at `path`, or the default one if there is no such file.
    pub fn load_if_present(path: &Path) -> anyhow::Result<Self> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        Self::load(path)
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_implicit_config_may_be_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.toml");

        assert!(
            Config::load_if_present(&missing)
                .unwrap()
                .packages
                .is_empty()
        );
        let error = Config::load(&missing).unwrap_err().to_string();
        assert!(error.contains("nope.toml"), "{error}");
        assert!(Config::load(dir.path()).is_err());
    }

    #[test]
    fn both_loaders_read_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sift.toml");
        std::fs::write(&path, "[package.app]\nentries = [\"src/main.ts\"]\n").unwrap();

        for config in [Config::load(&path), Config::load_if_present(&path)] {
            assert_eq!(config.unwrap().packages["app"].entries, ["src/main.ts"]);
        }
    }
}
