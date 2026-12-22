use serde_json::Value;
use std::collections::BTreeMap;

/// Conditions tried before any other.
const PREFERRED_CONDITIONS: &[&str] = &["types", "import", "default", "require"];

/// The `exports` field of a manifest: subpath → target.
#[derive(Debug, Default)]
pub struct Subpaths {
    targets: BTreeMap<String, Value>,
}

impl Subpaths {
    /// `None` when the package doesn't restrict what can be imported.
    pub fn from_exports(exports: Option<&Value>) -> Option<Self> {
        let targets = match exports? {
            Value::Null => return None,
            // Without subpath keys, the object holds the conditions of the root.
            Value::Object(map) if map.keys().any(|k| k.starts_with('.')) => {
                map.clone().into_iter().collect()
            }
            target => BTreeMap::from([(".".to_string(), target.clone())]),
        };
        Some(Self { targets })
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.targets.keys().map(String::as_str)
    }

    /// What `subpath` can stand for, most preferred first; empty when nothing
    /// matches it.
    pub fn targets(&self, subpath: &str) -> Vec<String> {
        self.targets
            .get(subpath)
            .map_or_default(leaves)
            .into_iter()
            .map(str::to_string)
            .collect()
    }
}

/// Every string in a target, under any condition: which conditions apply
/// depends on the tool that loads the package.
fn leaves(target: &Value) -> Vec<&str> {
    match target {
        Value::String(s) => vec![s],
        Value::Array(fallbacks) => fallbacks.iter().flat_map(leaves).collect(),
        Value::Object(conditions) => {
            let preferred = PREFERRED_CONDITIONS
                .iter()
                .filter_map(|c| conditions.get(*c));
            let others = conditions
                .iter()
                .filter(|(c, _)| !PREFERRED_CONDITIONS.contains(&c.as_str()))
                .map(|(_, target)| target);
            preferred.chain(others).flat_map(leaves).collect()
        }
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::Located;
    use crate::analyze::Report;
    use crate::analyze::analyze;
    use crate::config::Config;
    use crate::workspace::Workspace;
    use serde_json::json;

    const TSCONFIG: &str = r#"{ "compilerOptions": { "outDir": "dist", "rootDir": "src" } }"#;

    /// Analyzes packages `a` (compiled from `src` to `dist`) and `b`, which
    /// runs `src/main.ts` and depends on `a`.
    fn report(a: &str, main: &str, files: &[(&str, &str)]) -> Report {
        let dir = tempfile::tempdir().unwrap();
        let fixed = [
            ("package.json", r#"{ "workspaces": ["packages/*"] }"#),
            ("packages/a/package.json", a),
            ("packages/a/tsconfig.json", TSCONFIG),
            (
                "packages/b/package.json",
                r#"{ "name": "b", "main": "src/main.ts", "dependencies": { "a": "*" } }"#,
            ),
            ("packages/b/src/main.ts", main),
        ];
        for (path, text) in fixed.iter().chain(files) {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let workspace = Workspace::load(dir.path(), &Config::default()).unwrap();
        analyze(&workspace).unwrap()
    }

    fn unused_files(report: &Report) -> Vec<&str> {
        report
            .unused_files
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap())
            .collect()
    }

    fn names(items: &[Located]) -> Vec<&str> {
        items.iter().map(|l| l.name.as_str()).collect()
    }

    #[test]
    fn condition_order() {
        let target = json!({
            "browser": "./browser.js",
            "require": "./r.cjs",
            "import": { "node": null, "types": "./i.d.ts", "default": ["./i.js", "./j.js"] },
        });
        assert_eq!(
            leaves(&target),
            ["./i.d.ts", "./i.js", "./j.js", "./r.cjs", "./browser.js"]
        );
    }

    #[test]
    fn types_condition_maps_to_the_source() {
        let report = report(
            r#"{ "name": "a", "exports": { ".": { "types": "./dist/index.d.ts", "import": "./dist/index.js" } } }"#,
            "import { x } from \"a\";\nx;\n",
            &[(
                "packages/a/src/index.ts",
                "export const x = 1;\nexport const y = 1;\n",
            )],
        );
        assert_eq!(unused_files(&report), Vec::<&str>::new());
        assert_eq!(names(&report.unused_exports), ["y"]);
    }

    #[test]
    fn root_exports_without_subpaths() {
        for exports in [
            r#""./src/index.ts""#,
            r#"["./src/index.ts"]"#,
            r#"{ "import": "./src/index.ts" }"#,
            r#"{ "worker": { "custom": "./src/index.ts" } }"#,
        ] {
            let report = report(
                &format!(r#"{{ "name": "a", "exports": {exports} }}"#),
                "import { x } from \"a\";\nx;\n",
                &[("packages/a/src/index.ts", "export const x = 1;\n")],
            );
            assert_eq!(report, Report::default(), "{exports}");
        }
    }

    #[test]
    fn condition_that_does_not_resolve_falls_through() {
        for target in [
            r#"{ "types": "./gen/index.d.ts", "import": "./dist/index.js" }"#,
            r#"{ "types": "./types.d.ts", "import": "./dist/index.js" }"#,
            r#"{ "default": "./gen/index.js", "development": "./src/index.ts" }"#,
            r#"["./gen/index.js", "./src/index.ts"]"#,
        ] {
            let report = report(
                &format!(r#"{{ "name": "a", "exports": {{ ".": {target} }} }}"#),
                "import { x } from \"a\";\nx;\n",
                &[
                    ("packages/a/src/index.ts", "export const x = 1;\n"),
                    ("packages/a/types.d.ts", "export const x: number;\n"),
                ],
            );
            assert_eq!(report, Report::default(), "{target}");
        }
    }
}
