use crate::workspace::normalize;
use crate::workspace::package_name;
use crate::workspace::types_package;
use anyhow::Context;
use anyhow::bail;
use jsonc_parser::ParseOptions;
use jsonc_parser::parse_to_serde_value;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;

/// What a package's `tsconfig*.json` files say, with `extends` applied.
#[derive(Debug, Default)]
pub struct TsConfigs {
    /// Where `tsc` writes each source root, one per config that sets `outDir`.
    pub outputs: Vec<Output>,
    /// Packages named by `compilerOptions.types` and `extends`.
    pub packages: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub out_dir: PathBuf,
    pub root_dir: PathBuf,
}

impl Output {
    /// `<out_dir>/x.js` → `<root_dir>/x.js`; extension substitution is left to
    /// module resolution.
    pub fn source_of(&self, path: &Path) -> Option<PathBuf> {
        path.strip_prefix(&self.out_dir)
            .ok()
            .map(|rest| self.root_dir.join(rest))
    }
}

#[derive(Debug, Default)]
struct Resolved {
    out_dir: Option<PathBuf>,
    root_dir: Option<PathBuf>,
}

pub fn load(dir: &Path) -> anyhow::Result<TsConfigs> {
    let mut configs = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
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
        let resolved = resolve(&config, &mut result.packages, &mut Vec::new())?;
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

fn resolve(
    path: &Path,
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
        let inherited = resolve(&parent_path, packages, stack)?;
        resolved.out_dir = inherited.out_dir.or(resolved.out_dir);
        resolved.root_dir = inherited.root_dir.or(resolved.root_dir);
    }

    let option = |key: &str| {
        config
            .pointer(&format!("/compilerOptions/{key}"))
            .and_then(Value::as_str)
            .map(|p| normalize(&config_dir.join(p)))
    };
    resolved.out_dir = option("outDir").or(resolved.out_dir);
    resolved.root_dir = option("rootDir").or(resolved.root_dir);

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

    #[test]
    fn extends_chain_and_default_root_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
        write(
            "base.json",
            r#"{ "extends": "@tsconfig/node24/tsconfig.json", "compilerOptions": { "types": ["node"] } }"#,
        );
        write(
            "tsconfig.json",
            r#"{ "extends": "./base", "compilerOptions": { "outDir": "out" } }"#,
        );
        write(
            "tsconfig_build.json",
            r#"{ "extends": ["./tsconfig.json"], "compilerOptions": { "rootDir": "lib" } }"#,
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
        let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
        write(
            "tsconfig.base.json",
            r#"{ "compilerOptions": { "outDir": "out" } }"#,
        );
        write("tsconfig.json", r#"{ "extends": "./tsconfig.base" }"#);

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
    fn comments_and_trailing_commas() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{
                // line comment
                "compilerOptions": {
                    /* block comment */
                    "outDir": "out", // https://example.com
                    "types": ["node",],
                },
            }"#,
        )
        .unwrap();

        let configs = load(root).unwrap();

        assert_eq!(configs.outputs[0].out_dir, root.join("out"));
        assert!(configs.packages.contains("node"));
    }

    #[test]
    fn config_without_a_value() {
        for text in ["", "\n", "// nothing here\n"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("tsconfig.json"), text).unwrap();

            let configs = load(dir.path()).unwrap();

            assert!(configs.outputs.is_empty(), "{text:?}");
        }
    }

    #[test]
    fn malformed_config_is_an_error_naming_the_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tsconfig.json"), r#"{ "compilerOptions": "#).unwrap();

        let error = format!("{:#}", load(dir.path()).unwrap_err());

        assert!(error.contains("tsconfig.json"), "{error}");
    }
}
