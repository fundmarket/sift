use serde_json::Value;
use std::collections::BTreeMap;

/// Conditions tried before any other.
const PREFERRED_CONDITIONS: &[&str] = &["types", "import", "default", "require"];

/// The `exports` or `imports` field of a manifest: subpath, or pattern with a
/// `*`, → target.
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

    pub fn from_imports(imports: Option<&Value>) -> Self {
        let targets = imports
            .and_then(Value::as_object)
            .map_or_default(|map| map.clone().into_iter().collect());
        Self { targets }
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.targets.keys().map(String::as_str)
    }

    /// What `subpath` can stand for, most preferred first; empty when nothing
    /// matches it or a `null` target excludes it.
    pub fn targets(&self, subpath: &str) -> Vec<String> {
        if let Some(target) = self.targets.get(subpath)
            && !subpath.contains('*')
        {
            return leaves(target).into_iter().map(str::to_string).collect();
        }
        self.targets
            .iter()
            .filter_map(|(key, target)| Some((key, target, star_in_key(key, subpath)?)))
            .max_by_key(|(key, ..)| (key.find('*'), key.len()))
            .map_or_default(|(_, target, star)| {
                leaves(target)
                    .into_iter()
                    .map(|t| t.replace('*', star))
                    .collect()
            })
    }

    /// Subpaths a pattern may give to `path`, which is relative to the package.
    /// A more specific key can still map them elsewhere.
    pub fn subpaths_naming(&self, path: &str) -> Vec<String> {
        self.targets
            .iter()
            .filter(|(key, _)| key.contains('*'))
            .flat_map(|(key, target)| {
                leaves(target)
                    .into_iter()
                    .filter_map(|t| star_in_target(t.strip_prefix("./").unwrap_or(t), path))
                    .map(|star| key.replace('*', star))
            })
            .collect()
    }
}

/// What the `*` in `key` stands for in `subpath`. It may span `/` but not be
/// empty.
fn star_in_key<'a>(key: &str, subpath: &'a str) -> Option<&'a str> {
    let (before, after) = key.split_once('*')?;
    subpath
        .strip_prefix(before)?
        .strip_suffix(after)
        .filter(|star| !star.is_empty())
}

/// What every `*` in `target` stands for in `path`. `*.ts` doesn't stand for
/// the declaration files `*.d.ts`.
fn star_in_target<'a>(target: &str, path: &'a str) -> Option<&'a str> {
    let start = target.find('*')?;
    let count = target.matches('*').count();
    let len = path.len().checked_sub(target.len() - count)? / count;
    let star = path.get(start..start + len)?;
    (len > 0 && !star.ends_with(".d") && target.replace('*', star) == path).then_some(star)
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
    fn stars() {
        assert_eq!(star_in_key("./*", "./a/b"), Some("a/b"));
        assert_eq!(star_in_key("./*.js", "./a.js"), Some("a"));
        assert_eq!(star_in_key("./a*a", "./a"), None);
        assert_eq!(star_in_key("./a/*", "./a/"), None);
        assert_eq!(star_in_target("dist/*.js", "dist/a/b.js"), Some("a/b"));
        assert_eq!(star_in_target("dist/*/*.js", "dist/ab/ab.js"), Some("ab"));
        assert_eq!(star_in_target("dist/*/*.js", "dist/ab/cd.js"), None);
        assert_eq!(star_in_target("dist/*.js", "dist/æ.js"), Some("æ"));
        assert_eq!(star_in_target("src/*.ts", "src/a.d.ts"), None);
        assert_eq!(star_in_target("dist/x", "dist/x"), None);
    }

    #[test]
    fn most_specific_pattern_wins() {
        let subpaths = Subpaths::from_exports(Some(&json!({
            "./*": "./any/*.js",
            "./*.css": "./css/*.css",
            "./features/*": "./features/*.js",
            "./features/internal/*": null,
            "./features/internal/open": "./open.js",
        })))
        .unwrap();
        for (subpath, target) in [
            ("./x", &["./any/x.js"][..]),
            ("./x.css", &["./css/x.css"]),
            ("./features/x/y", &["./features/x/y.js"]),
            ("./features/internal/x", &[]),
            ("./features/internal/open", &["./open.js"]),
            (".", &[]),
        ] {
            assert_eq!(subpaths.targets(subpath), target, "{subpath}");
        }
    }

    #[test]
    fn pattern_targets_are_public() {
        for target in [
            r#""./dist/*.js""#,
            r#""./dist/*""#,
            r#""./src/*.ts""#,
            r#""./src/*""#,
            r#"{ "types": "./dist/*.d.ts", "import": "./dist/*.js" }"#,
        ] {
            let report = report(
                &format!(
                    r#"{{ "name": "a", "exports": {{ "./*": {target}, "./internal/*": null }} }}"#
                ),
                "import { x } from \"a/foo\";\nimport { y } from \"a/nested/bar\";\nx;\ny;\n",
                &[
                    ("packages/a/src/foo.ts", "export const x = 1;\n"),
                    ("packages/a/src/nested/bar.ts", "export const y = 1;\n"),
                    ("packages/a/src/unimported.ts", "export const z = 1;\n"),
                    ("packages/a/src/internal/secret.ts", "export const s = 1;\n"),
                ],
            );
            assert_eq!(unused_files(&report), ["secret.ts"], "{target}");
            assert_eq!(names(&report.unused_exports), ["z"], "{target}");
        }
    }

    #[test]
    fn pattern_with_a_directory_per_subpath() {
        let report = report(
            r#"{ "name": "a", "exports": { "./*": "./dist/*/index.js" } }"#,
            "",
            &[
                ("packages/a/src/foo/index.ts", ""),
                ("packages/a/src/foo/helper.ts", ""),
            ],
        );
        assert_eq!(unused_files(&report), ["helper.ts"]);
    }

    #[test]
    fn unresolved_workspace_imports() {
        for (a, specifier) in [
            (r#"{ "name": "a" }"#, "a"),
            (r#"{ "name": "a" }"#, "a/nope"),
            (r#"{ "name": "a" }"#, "a/nope.css"),
            (r#"{ "name": "a", "main": "dist/gone.js" }"#, "a"),
            (r#"{ "name": "a", "exports": "./src/x.ts" }"#, "a/src/x"),
            (
                r#"{ "name": "a", "exports": { "./x": "./src/x.ts" } }"#,
                "a",
            ),
            (
                r#"{ "name": "a", "exports": { "./*": "./src/*.ts" } }"#,
                "a/nope",
            ),
            (
                r#"{ "name": "a", "exports": { "./*": "./src/*.ts", "./x": null } }"#,
                "a/x",
            ),
        ] {
            let report = report(
                a,
                &format!("import \"{specifier}\";\n"),
                &[("packages/a/src/x.ts", ""), ("packages/a/styles.css", "")],
            );
            assert_eq!(names(&report.unresolved_imports), [specifier], "{a}");
            assert!(report.unused_dependencies.is_empty(), "{a}");
            assert!(report.unlisted_dependencies.is_empty(), "{a}");
        }
    }

    #[test]
    fn unresolved_type_imports() {
        let report = report(
            r#"{ "name": "a", "main": "src/x.ts" }"#,
            "export type A = import(\"a\").A;\ntype N = import(\"a/nope\").N;\n",
            &[("packages/a/src/x.ts", "export type A = 1;\n")],
        );
        assert_eq!(names(&report.unresolved_imports), ["a/nope"]);
        assert!(report.unused_dependencies.is_empty());
    }

    #[test]
    fn imports_of_existing_files_are_resolved() {
        for (a, specifier) in [
            (r#"{ "name": "a" }"#, "a/styles.css"),
            (r#"{ "name": "a" }"#, "a/styles.css?inline"),
            (r#"{ "name": "a" }"#, "a/package.json"),
            (r#"{ "name": "a" }"#, "a/dist/generated.js"),
            (r#"{ "name": "a" }"#, "a/dist/generated"),
            (r#"{ "name": "a", "main": "dist/generated" }"#, "a"),
            (r#"{ "name": "a", "main": "styles.css" }"#, "a"),
            (r#"{ "name": "a", "style": "styles.css" }"#, "a"),
            (r#"{ "name": "a", "main": "data.json" }"#, "a"),
            (r#"{ "name": "a", "types": "./types.d.ts" }"#, "a"),
            (r#"{ "name": "a", "exports": "./dist/generated.js" }"#, "a"),
            (
                r#"{ "name": "a", "exports": { "./theme": "./styles.css" } }"#,
                "a/theme",
            ),
            (
                r#"{ "name": "a", "exports": { "./css/*": "./*.css" } }"#,
                "a/css/styles",
            ),
            (
                r#"{ "name": "a", "exports": { "./*": "./dist/*" } }"#,
                "a/nested/source.css",
            ),
        ] {
            let report = report(
                a,
                &format!("import \"{specifier}\";\n"),
                &[
                    ("packages/a/styles.css", ""),
                    ("packages/a/data.json", "{}"),
                    ("packages/a/types.d.ts", ""),
                    ("packages/a/dist/generated.js", ""),
                    ("packages/a/src/nested/source.css", ""),
                ],
            );
            assert_eq!(report, Report::default(), "{a} {specifier}");
        }
    }

    #[test]
    fn package_importing_itself_by_name() {
        let report = report(
            r#"{ "name": "a", "exports": { ".": "./src/index.ts", "./x": "./src/x.ts" } }"#,
            "import \"a\";\n",
            &[
                (
                    "packages/a/src/index.ts",
                    "import { x } from \"a/x\";\nx;\n",
                ),
                ("packages/a/src/x.ts", "export const x = 1;\n"),
            ],
        );
        assert_eq!(report, Report::default());
    }

    #[test]
    fn excluded_subpath_is_not_linked() {
        let report = report(
            r#"{ "name": "a", "exports": { "./*": "./dist/*.js", "./src/internal/*": null } }"#,
            "import { s } from \"a/src/internal/secret\";\ns;\n",
            &[("packages/a/src/internal/secret.ts", "export const s = 1;\n")],
        );
        assert_eq!(names(&report.unused_exports), ["s"]);
        assert_eq!(names(&report.unresolved_imports), ["a/src/internal/secret"]);
    }

    #[test]
    fn subpath_imports() {
        let report = report(
            r##"{
                "name": "a",
                "main": "dist/index.js",
                "dependencies": { "native": "1", "patterned": "1", "unused": "1" },
                "devDependencies": { "@types/node": "24" },
                "imports": {
                    "#util": "./src/util.ts",
                    "#compiled": { "types": "./dist/compiled.d.ts", "default": "./dist/compiled.js" },
                    "#lib/*": "./src/lib/*.ts",
                    "#lib/private/*": null,
                    "#dep": { "node": "native", "default": "./src/polyfill.ts" },
                    "#pkg/*": "patterned/*",
                    "#fs": "node:fs",
                    "#undeclared": "undeclared",
                    "#styles": "./src/styles.css",
                    "#gone": "./src/gone.ts",
                    "#loop": "#loop"
                }
            }"##,
            "",
            &[
                (
                    "packages/a/src/index.ts",
                    "import { u } from \"#util\";\nimport \"#compiled\";\nimport \"#lib/a/b\";\nimport \"#lib/private/c\";\nimport \"#dep\";\nimport \"#pkg/x\";\nimport \"#fs\";\nimport \"#undeclared\";\nimport \"#styles\";\nimport \"#gone\";\nimport \"#loop\";\nimport \"#nope\";\nimport \"./raw.js#fragment\";\nimport \"./raw.js?raw\";\nu;\n",
                ),
                (
                    "packages/a/src/util.ts",
                    "export const u = 1;\nexport const v = 1;\n",
                ),
                ("packages/a/src/compiled.ts", ""),
                ("packages/a/src/lib/a/b.ts", ""),
                ("packages/a/src/lib/private/c.ts", ""),
                ("packages/a/src/polyfill.ts", ""),
                ("packages/a/src/raw.ts", ""),
                ("packages/a/src/styles.css", ""),
            ],
        );
        assert_eq!(unused_files(&report), ["c.ts"]);
        assert_eq!(names(&report.unused_exports), ["v"]);
        assert_eq!(names(&report.unlisted_dependencies), ["undeclared"]);
        assert_eq!(
            names(&report.unresolved_imports),
            ["#lib/private/c", "#gone", "#loop", "#nope"]
        );
        assert_eq!(names(&report.unused_dependencies), ["unused", "a"]);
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
