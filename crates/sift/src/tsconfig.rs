use crate::resolve::Output;
use crate::resolve::normalize;
use crate::specifier::package_name;
use crate::specifier::types_package;
use anyhow::Context;
use anyhow::bail;
use jsonc_parser::ParseOptions;
use jsonc_parser::parse_to_serde_value;
use serde_json::Value;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;

/// Stands for the directory of the config being compiled, also in configs it
/// extends. TypeScript expands it only at the start of a path.
const CONFIG_DIR: &str = "${configDir}";

/// What a package's `tsconfig*.json` files say, with `extends` applied.
#[derive(Debug, Default)]
pub struct TsConfigs {
    /// Where `tsc` writes each source root, one per config that sets `outDir`.
    pub outputs: Vec<Output>,
    /// Import aliases, one per config that sets `paths`.
    pub paths: Vec<Paths>,
    /// Packages named by `compilerOptions.types` and `extends`.
    pub packages: BTreeSet<String>,
}

/// `compilerOptions.paths`: specifier patterns with at most one `*`, each with
/// the targets to try in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    base: PathBuf,
    patterns: BTreeMap<String, Vec<String>>,
}

impl Paths {
    /// The files `specifier` may stand for. As in TypeScript, only the best
    /// matching pattern counts: an exact one, or else the longest prefix.
    pub fn candidates(&self, specifier: &str) -> Vec<PathBuf> {
        let exact = self.patterns.get(specifier).map(|targets| (targets, ""));
        let best = exact.or_else(|| {
            self.patterns
                .iter()
                .filter_map(|(pattern, targets)| {
                    let (prefix, suffix) = pattern.split_once('*')?;
                    let matched = specifier.strip_prefix(prefix)?.strip_suffix(suffix)?;
                    Some((prefix.len(), targets, matched))
                })
                .max_by_key(|(prefix_len, ..)| *prefix_len)
                .map(|(_, targets, matched)| (targets, matched))
        });
        let Some((targets, matched)) = best else {
            return vec![];
        };
        targets
            .iter()
            .map(|target| normalize(&self.base.join(target.replacen('*', matched, 1))))
            .collect()
    }
}

#[derive(Debug, Default)]
struct Resolved {
    out_dir: Option<PathBuf>,
    root_dir: Option<PathBuf>,
    base_url: Option<PathBuf>,
    paths: Option<Paths>,
}

pub fn load(dir: &Path) -> anyhow::Result<TsConfigs> {
    let mut configs = Vec::new();
    let listing = || format!("listing {}", dir.display());
    for entry in std::fs::read_dir(dir).with_context(listing)? {
        let path = entry.with_context(listing)?.path();
        let is_tsconfig = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("tsconfig") && n.ends_with(".json"));
        if is_tsconfig {
            configs.push(path);
        }
    }
    configs.sort();

    let mut result = TsConfigs::default();
    for config in configs {
        let resolved = resolve(&config, dir, &mut result.packages, &mut Vec::new())?;
        if let Some(mut paths) = resolved.paths {
            // `baseUrl` applies to inherited `paths` too, whichever config sets it.
            if let Some(base_url) = resolved.base_url {
                paths.base = base_url;
            }
            if !result.paths.contains(&paths) {
                result.paths.push(paths);
            }
        }
        if let Some(out_dir) = resolved.out_dir {
            // TypeScript 6+ defaults `rootDir` to the directory of the config
            // being compiled, not to the common root of the inputs.
            let root_dir = resolved.root_dir.unwrap_or_else(|| dir.to_path_buf());
            let output = Output { out_dir, root_dir };
            if !result.outputs.contains(&output) {
                result.outputs.push(output);
            }
        }
    }
    Ok(result)
}

/// Reads the config at `path`, which the one being compiled in `compiled_dir`
/// is or extends.
fn resolve(
    path: &Path,
    compiled_dir: &Path,
    packages: &mut BTreeSet<String>,
    stack: &mut Vec<PathBuf>,
) -> anyhow::Result<Resolved> {
    if stack.contains(&path.to_path_buf()) {
        bail!("{}: `extends` cycle", path.display());
    }
    stack.push(path.to_path_buf());
    let config = read_jsonc(path)?;
    let config_dir = path.parent().unwrap_or(Path::new(""));

    let extends: Vec<&str> = match config.get("extends") {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    let mut resolved = Resolved::default();
    for parent in extends {
        if !parent.starts_with('.') {
            packages.insert(package_name(parent).to_string());
            continue;
        }
        let parent_path = normalize(&config_dir.join(parent));
        let parent_path = if parent_path.is_file() {
            parent_path
        } else {
            let mut with_json = parent_path.into_os_string();
            with_json.push(".json");
            PathBuf::from(with_json)
        };
        let inherited = resolve(&parent_path, compiled_dir, packages, stack)?;
        resolved.out_dir = inherited.out_dir.or(resolved.out_dir);
        resolved.root_dir = inherited.root_dir.or(resolved.root_dir);
        resolved.base_url = inherited.base_url.or(resolved.base_url);
        resolved.paths = inherited.paths.or(resolved.paths);
    }

    let option = |key: &str| {
        config
            .pointer(&format!("/compilerOptions/{key}"))
            .and_then(Value::as_str)
            .map(|p| normalize(&config_dir.join(expand(p, compiled_dir))))
    };
    resolved.out_dir = option("outDir").or(resolved.out_dir);
    resolved.root_dir = option("rootDir").or(resolved.root_dir);
    resolved.base_url = option("baseUrl").or(resolved.base_url);

    let paths = config
        .pointer("/compilerOptions/paths")
        .and_then(Value::as_object)
        .map(|patterns| Paths {
            base: config_dir.to_path_buf(),
            patterns: patterns
                .iter()
                .map(|(pattern, targets)| {
                    let targets = targets.as_array().into_iter().flatten();
                    let targets = targets
                        .filter_map(Value::as_str)
                        .map(|t| expand(t, compiled_dir));
                    (pattern.clone(), targets.collect())
                })
                .collect(),
        });
    resolved.paths = paths.or(resolved.paths);

    let types = config
        .pointer("/compilerOptions/types")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    for t in types {
        packages.insert(package_name(t).to_string());
        packages.insert(types_package(package_name(t)));
    }

    stack.pop();
    Ok(resolved)
}

/// An expanded path is absolute, so joining it to any base leaves it as is.
fn expand(path: &str, compiled_dir: &Path) -> String {
    match path.strip_prefix(CONFIG_DIR) {
        Some(rest) => compiled_dir
            .join(rest.trim_start_matches('/'))
            .to_string_lossy()
            .into_owned(),
        None => path.to_string(),
    }
}

/// Unlike `package.json`, a tsconfig may hold comments and trailing commas, or
/// nothing at all, which reads as `null`.
fn read_jsonc(path: &Path) -> anyhow::Result<Value> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse_to_serde_value(&text, &ParseOptions::default())
        .with_context(|| format!("parsing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::write_files;

    #[test]
    fn extends_chain_and_default_root_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_files(
            root,
            &[
                (
                    "base.json",
                    r#"{ "extends": "@tsconfig/node24/tsconfig.json", "compilerOptions": { "types": ["node"] } }"#,
                ),
                (
                    "tsconfig.json",
                    r#"{ "extends": "./base", "compilerOptions": { "outDir": "out" } }"#,
                ),
                (
                    "tsconfig_build.json",
                    r#"{ "extends": ["./tsconfig.json"], "compilerOptions": { "rootDir": "lib" } }"#,
                ),
            ],
        );

        let configs = load(root).unwrap();

        assert_eq!(
            configs.outputs,
            [
                Output {
                    out_dir: root.join("out"),
                    root_dir: root.to_path_buf()
                },
                Output {
                    out_dir: root.join("out"),
                    root_dir: root.join("lib")
                },
            ]
        );
        assert_eq!(
            configs.packages.into_iter().collect::<Vec<_>>(),
            ["@tsconfig/node24", "@types/node", "node"]
        );
    }

    #[test]
    fn extends_a_dotted_name_without_its_extension() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_files(
            root,
            &[
                (
                    "tsconfig.base.json",
                    r#"{ "compilerOptions": { "outDir": "out" } }"#,
                ),
                ("tsconfig.json", r#"{ "extends": "./tsconfig.base" }"#),
            ],
        );

        let configs = load(root).unwrap();

        assert_eq!(
            configs.outputs,
            [Output {
                out_dir: root.join("out"),
                root_dir: root.to_path_buf()
            }]
        );
    }

    #[test]
    fn config_dir_is_that_of_the_compiled_config() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let package = root.join("app");
        write_files(
            root,
            &[
                (
                    "tsconfig.base.json",
                    r#"{ "compilerOptions": {
                        "outDir": "${configDir}/dist",
                        "rootDir": "${configDir}/src",
                        "paths": { "@/*": ["${configDir}/src/*", "./shared/*", "./${configDir}/*"] }
                    } }"#,
                ),
                (
                    "shared/tsconfig.json",
                    r#"{ "extends": "../tsconfig.base.json" }"#,
                ),
                (
                    "app/tsconfig.a.json",
                    r#"{ "extends": "../shared/tsconfig.json" }"#,
                ),
                (
                    "app/tsconfig.b.json",
                    r#"{ "extends": "../tsconfig.base.json", "compilerOptions": { "baseUrl": "${configDir}/lib" } }"#,
                ),
            ],
        );

        let configs = load(&package).unwrap();

        assert_eq!(
            configs.outputs,
            [Output {
                out_dir: package.join("dist"),
                root_dir: package.join("src")
            }]
        );
        let candidates: Vec<_> = configs.paths.iter().map(|p| p.candidates("@/x")).collect();
        assert_eq!(
            candidates,
            [
                [
                    package.join("src/x"),
                    root.join("shared/x"),
                    root.join("${configDir}/x")
                ],
                [
                    package.join("src/x"),
                    package.join("lib/shared/x"),
                    package.join("lib/${configDir}/x")
                ],
            ]
        );
    }

    #[test]
    fn comments_and_trailing_commas() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_files(
            root,
            &[(
                "tsconfig.json",
                r#"{
                // line comment
                "compilerOptions": {
                    /* block comment */
                    "outDir": "out", // https://example.com
                    "types": ["node",],
                },
            }"#,
            )],
        );

        let configs = load(root).unwrap();

        assert_eq!(configs.outputs[0].out_dir, root.join("out"));
        assert!(configs.packages.contains("node"));
    }

    #[test]
    fn config_without_a_value() {
        for text in ["", "\n", "// nothing here\n"] {
            let dir = tempfile::tempdir().unwrap();
            write_files(dir.path(), &[("tsconfig.json", text)]);

            let configs = load(dir.path()).unwrap();

            assert!(configs.outputs.is_empty(), "{text:?}");
        }
    }

    #[test]
    fn malformed_config_is_an_error_naming_the_file() {
        let dir = tempfile::tempdir().unwrap();
        write_files(dir.path(), &[("tsconfig.json", r#"{ "compilerOptions": "#)]);

        let error = format!("{:#}", load(dir.path()).unwrap_err());

        assert!(error.contains("tsconfig.json"), "{error}");
    }

    #[test]
    fn unreadable_directory_is_an_error_naming_it() {
        let dir = tempfile::tempdir().unwrap();

        let error = format!("{:#}", load(&dir.path().join("gone")).unwrap_err());

        assert!(error.contains("gone"), "{error}");
    }

    fn paths(base: &str, patterns: &[(&str, &[&str])]) -> Paths {
        Paths {
            base: PathBuf::from(base),
            patterns: patterns
                .iter()
                .map(|(pattern, targets)| {
                    let targets = targets.iter().map(|t| t.to_string()).collect();
                    (pattern.to_string(), targets)
                })
                .collect(),
        }
    }

    #[test]
    fn best_matching_pattern_wins() {
        let paths = paths(
            "/p",
            &[
                ("*", &["./any/*"]),
                ("@/*", &["./src/*", "./generated/*"]),
                ("@/ui/*", &["../ui/src/*"]),
                ("@/ui/button", &["./src/button.ts"]),
                ("ab*bc", &["./overlap/*"]),
            ],
        );
        let candidates = |specifier| paths.candidates(specifier);

        assert_eq!(
            candidates("@/ui/button"),
            [PathBuf::from("/p/src/button.ts")]
        );
        assert_eq!(candidates("@/ui/link"), [PathBuf::from("/ui/src/link")]);
        assert_eq!(
            candidates("@/util/a"),
            [
                PathBuf::from("/p/src/util/a"),
                PathBuf::from("/p/generated/util/a")
            ]
        );
        assert_eq!(candidates("abc"), [PathBuf::from("/p/any/abc")]);
    }

    #[test]
    fn inherited_paths_are_relative_to_their_config_or_base_url() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let package = root.join("app");
        write_files(
            root,
            &[
                (
                    "tsconfig.base.json",
                    r#"{ "compilerOptions": { "paths": { "@/*": ["./shared/*"] } } }"#,
                ),
                (
                    "app/tsconfig.a.json",
                    r#"{ "extends": "../tsconfig.base.json" }"#,
                ),
                (
                    "app/tsconfig.b.json",
                    r#"{ "extends": "../tsconfig.base.json", "compilerOptions": { "baseUrl": "src" } }"#,
                ),
                (
                    "app/tsconfig.c.json",
                    r##"{ "extends": "../tsconfig.base.json", "compilerOptions": { "paths": { "#/*": ["./*"] } } }"##,
                ),
            ],
        );

        let configs = load(&package).unwrap();

        let candidates: Vec<_> = configs.paths.iter().map(|p| p.candidates("@/x")).collect();
        assert_eq!(
            candidates,
            [
                vec![root.join("shared/x")],
                vec![package.join("src/shared/x")],
                vec![]
            ]
        );
    }
}
