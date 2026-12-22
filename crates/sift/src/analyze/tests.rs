use super::*;
use crate::config::Config;
use crate::fixture::write_files;

fn names(items: &[Located]) -> Vec<String> {
    items
        .iter()
        .map(|l| {
            format!(
                "{}:{}",
                l.path.file_name().unwrap().to_string_lossy(),
                l.name
            )
        })
        .collect()
}

fn bare_names(items: &[Located]) -> Vec<&str> {
    items.iter().map(|l| l.name.as_str()).collect()
}

fn unused_files(report: &Report) -> Vec<&str> {
    report
        .unused_files
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap())
        .collect()
}

#[test]
fn finds_unused_files_exports_and_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_files(
        root,
        &[
            ("package.json", r#"{ "workspaces": ["packages/*"] }"#),
            (
                "node_modules/typescript/package.json",
                r#"{ "name": "typescript", "bin": { "tsc": "./bin/tsc", "tsserver": "./bin/tsserver" } }"#,
            ),
            (
                "packages/lib/package.json",
                r#"{
                "name": "@x/lib", "main": "build/index.js",
                "scripts": { "build": "tsc" },
                "dependencies": { "luxon": "1", "unused-dep": "1" },
                "devDependencies": { "@types/luxon": "1", "@types/oracledb": "1", "typescript": "5" }
            }"#,
            ),
            (
                "packages/lib/tsconfig.json",
                r#"{ "compilerOptions": { "outDir": "build", "rootDir": "src" } }"#,
            ),
            ("packages/lib/build/stale.js", "export const stale = 1;\n"),
            (
                "packages/lib/src/index.ts",
                "export * from \"./dates.js\";\nexport { helper, unusedReexport } from \"./helpers.js\";\n",
            ),
            (
                "packages/lib/src/dates.ts",
                "import { DateTime } from \"luxon\";\nexport const zone = \"Europe/Copenhagen\";\nexport const today = () => DateTime.now().setZone(zone);\nexport const tomorrow = () => DateTime.now();\n",
            ),
            (
                "packages/lib/src/helpers.ts",
                "export function helper() {}\nexport function unusedReexport() {}\n",
            ),
            (
                "packages/lib/src/orphan.ts",
                "import { helper } from \"./helpers.js\";\nexport const orphan = helper;\n",
            ),
            (
                "packages/app/package.json",
                r#"{
                "name": "app",
                "scripts": { "start": "node --import tsx ./src/main.ts" },
                "dependencies": { "@x/lib": "*", "tsx": "4" }
            }"#,
            ),
            (
                "packages/app/src/main.ts",
                "import { today, helper } from \"@x/lib\";\nimport * as fs from \"node:fs\";\nimport { z } from \"zod\";\nimport \"./missing.js\";\nexport const run = () => [today(), helper(), fs, z];\n",
            ),
        ],
    );

    let config = toml::from_str("[package.app]\nentries = [\"src/main.ts\"]\n").unwrap();
    let workspace = Workspace::load(root, &config).unwrap();
    let report = analyze(&workspace).unwrap();

    assert_eq!(unused_files(&report), ["orphan.ts"]);
    assert_eq!(
        names(&report.unused_exports),
        [
            "dates.ts:tomorrow",
            "helpers.ts:unusedReexport",
            "index.ts:unusedReexport"
        ]
    );
    assert_eq!(
        names(&report.unused_dependencies),
        ["package.json:unused-dep", "package.json:@types/oracledb"]
    );
    assert_eq!(names(&report.unlisted_dependencies), ["main.ts:zod"]);
    assert_eq!(names(&report.unresolved_imports), ["main.ts:./missing.js"]);
}

#[test]
fn tsconfig_paths_resolve_to_modules() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_files(
        root,
        &[
            ("package.json", r#"{ "workspaces": ["packages/*"] }"#),
            (
                "tsconfig.base.json",
                r#"{ "compilerOptions": { "paths": {
                        "@ui/*": ["./packages/ui/dist/*"],
                        "react": ["./node_modules/react/index.d.ts"]
                    } } }"#,
            ),
            ("node_modules/react/index.d.ts", "export {};\n"),
            ("packages/ui/package.json", r#"{ "name": "ui" }"#),
            (
                "packages/ui/tsconfig.json",
                r#"{ "compilerOptions": { "outDir": "dist", "rootDir": "src" } }"#,
            ),
            (
                "packages/ui/src/button.ts",
                "export const button = 1;\nexport const unused = 1;\n",
            ),
            (
                "packages/app/package.json",
                r#"{
                        "name": "app",
                        "main": "src/main.ts",
                        "dependencies": { "react": "19" }
                    }"#,
            ),
            (
                "packages/app/tsconfig.json",
                r##"{ "compilerOptions": { "paths": {
                        "config": ["./src/settings.ts"],
                        "util/*": ["./src/missing/*", "./src/util/*"],
                        "#/*": ["./src/*"],
                        "*": ["./src/vendor/*"]
                    } } }"##,
            ),
            (
                "packages/app/tsconfig.test.json",
                r#"{ "extends": "../../tsconfig.base.json" }"#,
            ),
            (
                "packages/app/src/main.ts",
                "import \"config\";\nimport \"util/a\";\nimport \"#/b\";\nimport \"#/style.css?inline\";\nimport { button } from \"@ui/button\";\nimport \"react\";\nimport \"node:fs\";\nimport \"zod\";\nimport \"#/../src/c.js\";\nbutton;\n",
            ),
            ("packages/app/src/settings.ts", ""),
            ("packages/app/src/util/a.ts", ""),
            ("packages/app/src/b.ts", ""),
            ("packages/app/src/c.ts", ""),
            ("packages/app/src/style.css", ""),
        ],
    );

    let workspace = Workspace::load(root, &Config::default()).unwrap();
    let report = analyze(&workspace).unwrap();

    assert_eq!(report.unused_files, Vec::<PathBuf>::new());
    assert_eq!(names(&report.unused_exports), ["button.ts:unused"]);
    assert_eq!(names(&report.unused_dependencies), Vec::<String>::new());
    assert_eq!(names(&report.unlisted_dependencies), ["main.ts:zod"]);
    assert_eq!(names(&report.unresolved_imports), Vec::<String>::new());
}

#[test]
fn alias_of_a_declared_package_uses_the_package() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_files(
        root,
        &[
            ("package.json", r#"{ "workspaces": ["packages/*"] }"#),
            ("packages/lib/package.json", r#"{ "name": "@x/lib" }"#),
            (
                "packages/lib/src/index.ts",
                "export const used = 1;\nexport const unused = 1;\n",
            ),
            (
                "packages/app/package.json",
                r#"{ "name": "app", "main": "src/main.ts", "dependencies": { "@x/lib": "*" } }"#,
            ),
            (
                "packages/app/tsconfig.json",
                r#"{ "compilerOptions": { "paths": { "@x/lib": ["../lib/src/index.ts"] } } }"#,
            ),
            (
                "packages/app/src/main.ts",
                "import { used } from \"@x/lib\";\nused;\n",
            ),
        ],
    );

    let workspace = Workspace::load(root, &Config::default()).unwrap();
    let report = analyze(&workspace).unwrap();

    assert_eq!(report.unused_files, Vec::<PathBuf>::new());
    assert_eq!(names(&report.unused_exports), ["index.ts:unused"]);
    assert_eq!(names(&report.unused_dependencies), Vec::<String>::new());
    assert_eq!(names(&report.unlisted_dependencies), Vec::<String>::new());
}

fn analyze_app(manifest: &str, files: &[(&str, &str)]) -> Report {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_files(
        root,
        &[
            ("package.json", r#"{ "workspaces": ["app"] }"#),
            ("app/package.json", manifest),
        ],
    );
    write_files(&root.join("app"), files);
    let config = toml::from_str("[package.app]\nentries = [\"src/main.ts\"]\n").unwrap();
    let workspace = Workspace::load(root, &config).unwrap();
    analyze(&workspace).unwrap()
}

#[test]
fn follows_every_way_of_naming_a_module() {
    let report = analyze_app(
        r#"{
                "name": "app",
                "dependencies": { "cjsdep": "1", "eqdep": "1", "typedep": "1", "refdep": "1" },
                "devDependencies": { "@types/node": "1", "@types/estree": "1", "@types/events": "1", "@types/jest": "1" }
            }"#,
        &[
            (
                "src/main.ts",
                r#"/// <reference types="refdep" />
/// <reference types="node" />
/// <reference types="jest" />
/// <reference types="events" />
/// <reference path="globals.ts" />
import e = require("eqdep");
type T = import("typedep").T;
type U = import("./types.js").U;
type N = import("estree").Node;
const c = require("cjsdep");
const r = require("./req.cjs");
const d = require("./data");
new Worker(new URL("./worker.ts", import.meta.url));
new Worker(new URL("bare-worker.js", import.meta.url));
export const z: [T, U, N] = [e, c, r, d];
"#,
            ),
            ("src/globals.ts", "export const g = 1;\n"),
            ("src/types.ts", "export type U = 1;\n"),
            ("src/req.cjs", "exports.a = 1;\n"),
            ("src/data.json", "{}"),
            ("src/worker.ts", "export const w = 1;\n"),
            ("src/bare-worker.ts", "export const b = 1;\n"),
        ],
    );
    assert_eq!(report, Report::default());
}

#[test]
fn urls_need_not_name_a_module() {
    let report = analyze_app(
        r#"{ "name": "app" }"#,
        &[
            (
                "src/main.ts",
                r#"new URL(".", import.meta.url);
new URL("./templates", import.meta.url);
new URL("created-later.json", import.meta.url);
new URL("https://example.com/x", import.meta.url);
"#,
            ),
            ("src/index.ts", "export const i = 1;\n"),
            ("src/templates/index.ts", "export const t = 1;\n"),
        ],
    );
    assert_eq!(unused_files(&report), ["index.ts", "index.ts"]);
    assert_eq!(
        Report {
            unused_files: vec![],
            ..report
        },
        Report::default()
    );
}

#[test]
fn names_missing_targets_once() {
    let report = analyze_app(
        r#"{ "name": "app" }"#,
        &[(
            "src/main.ts",
            r#"/// <reference types="typedep" />
/// <reference path="gone.d.ts" />
import { a } from "dep"; const b = require("dep"); type C = import("dep").C;
import { d } from "./gone.js"; const e = require("./gone.js"); type F = import("./gone.js").F;
export type T = import("typedep").T;
"#,
        )],
    );
    assert_eq!(
        names(&report.unlisted_dependencies),
        ["main.ts:typedep", "main.ts:dep"]
    );
    assert_eq!(
        names(&report.unresolved_imports),
        ["main.ts:./gone.d.ts", "main.ts:./gone.js"]
    );
}

#[test]
fn peer_and_optional_dependencies_are_listed_but_never_unused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_files(
        root,
        &[
            ("package.json", r#"{ "workspaces": ["lib"] }"#),
            (
                "lib/package.json",
                r#"{
                "name": "lib", "main": "index.ts",
                "peerDependencies": { "react": "19", "idle-peer": "1", "idle-both": "1" },
                "optionalDependencies": { "fsevents": "2", "idle-optional": "1" },
                "devDependencies": { "idle-both": "1" }
            }"#,
            ),
            (
                "lib/index.ts",
                "import \"react\";\nimport \"fsevents\";\nimport \"zod\";\n",
            ),
        ],
    );

    let workspace = Workspace::load(root, &Config::default()).unwrap();
    let report = analyze(&workspace).unwrap();

    assert_eq!(names(&report.unlisted_dependencies), ["index.ts:zod"]);
    assert_eq!(
        names(&report.unused_dependencies),
        ["package.json:idle-both"]
    );
}

#[test]
fn only_node_prefixed_specifiers_are_builtins() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_files(
        root,
        &[
            ("package.json", r#"{ "workspaces": ["browser", "server"] }"#),
            (
                "browser/package.json",
                r#"{
                "name": "browser", "main": "index.ts",
                "dependencies": { "events": "3" },
                "devDependencies": { "@types/node": "24" }
            }"#,
            ),
            (
                "browser/index.ts",
                "import \"events\";\nimport \"fs/promises\";\nimport \"virtual:pwa\";\nimport \"https://example.com/x.js\";\nimport \"data:text/javascript,0\";\n",
            ),
            (
                "server/package.json",
                r#"{
                "name": "server", "main": "index.ts",
                "devDependencies": { "@types/node": "24" }
            }"#,
            ),
            ("server/index.ts", "import \"node:fs\";\n"),
        ],
    );

    let workspace = Workspace::load(root, &Config::default()).unwrap();
    let report = analyze(&workspace).unwrap();

    assert_eq!(names(&report.unlisted_dependencies), ["index.ts:fs"]);
    assert_eq!(
        names(&report.unused_dependencies),
        ["package.json:@types/node"]
    );
    assert!(
        report.unused_dependencies[0]
            .path
            .ends_with("browser/package.json")
    );
    assert!(report.unresolved_imports.is_empty());
}

#[test]
fn nested_package_owns_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_files(
        root,
        &[
            ("package.json", r#"{ "workspaces": ["packages/**"] }"#),
            (
                "packages/outer/package.json",
                r#"{
                "name": "outer", "main": "index.ts",
                "dependencies": { "zod": "4", "tailwindcss": "4" }
            }"#,
            ),
            ("packages/outer/index.ts", "export {};\n"),
            (
                "packages/outer/inner/package.json",
                r#"{
                "name": "inner", "main": "index.ts",
                "dependencies": { "zod": "4", "tailwindcss": "4" }
            }"#,
            ),
            ("packages/outer/inner/index.ts", "import \"zod\";\n"),
            (
                "packages/outer/inner/style.css",
                "@import \"tailwindcss\";\n",
            ),
        ],
    );

    let workspace = Workspace::load(root, &Config::default()).unwrap();
    let files: Vec<_> = workspace
        .packages
        .iter()
        .map(|p| (p.name.as_str(), p.files.clone()))
        .collect();
    let outer = workspace.root.join("packages/outer");
    assert_eq!(
        files,
        [
            ("outer", BTreeSet::from([outer.join("index.ts")])),
            ("inner", BTreeSet::from([outer.join("inner/index.ts")])),
        ]
    );

    let report = analyze(&workspace).unwrap();
    assert!(report.unused_files.is_empty());
    assert!(report.unlisted_dependencies.is_empty());
    assert_eq!(
        names(&report.unused_dependencies),
        ["package.json:tailwindcss", "package.json:zod"]
    );
    assert!(
        report
            .unused_dependencies
            .iter()
            .all(|d| d.path == outer.join("package.json"))
    );
}

#[test]
fn scripts_name_dependencies_but_not_entry_points() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_files(
        root,
        &[
            ("package.json", r#"{ "workspaces": ["app"] }"#),
            (
                "app/package.json",
                r#"{
                "name": "app", "main": "dist/index.js",
                "scripts": {
                    "build": "rm -rf dist && tsc",
                    "lint": "eslint src",
                    "start": "node --import tsx ./src/main.ts"
                },
                "devDependencies": { "eslint": "9", "tsx": "4" }
            }"#,
            ),
            (
                "app/tsconfig.json",
                r#"{ "compilerOptions": { "outDir": "dist", "rootDir": "src" } }"#,
            ),
            ("app/src/index.ts", "export const unused = 1;\n"),
            ("app/src/main.ts", "console.log(1);\n"),
        ],
    );

    let workspace = Workspace::load(root, &Config::default()).unwrap();
    let report = analyze(&workspace).unwrap();

    assert_eq!(
        report.unused_files,
        [workspace.root.join("app/src/main.ts")]
    );
    assert_eq!(names(&report.unused_exports), ["index.ts:unused"]);
    assert!(report.unused_dependencies.is_empty());
}

#[test]
fn type_imports_follow_the_imports_field() {
    let report = analyze_app(
        r##"{
                "name": "app",
                "dependencies": { "dep": "1" },
                "imports": { "#types": "./src/types.ts", "#dep": "dep", "#zod": "zod" }
            }"##,
        &[
            (
                "src/main.ts",
                r##"export type A = import("#types").A;
export type D = import("#dep").D;
export type Z = import("#zod").Z;
export type N = import("#nope").N;
"##,
            ),
            ("src/types.ts", "export type A = 1;\n"),
        ],
    );
    assert_eq!(names(&report.unlisted_dependencies), ["main.ts:zod"]);
    assert_eq!(names(&report.unresolved_imports), ["main.ts:#nope"]);
    assert!(report.unused_files.is_empty());
    assert!(report.unused_dependencies.is_empty());
}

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
    write_files(dir.path(), &fixed);
    write_files(dir.path(), files);
    let workspace = Workspace::load(dir.path(), &Config::default()).unwrap();
    analyze(&workspace).unwrap()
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
        assert_eq!(bare_names(&report.unused_exports), ["z"], "{target}");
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
        assert_eq!(bare_names(&report.unresolved_imports), [specifier], "{a}");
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
    assert_eq!(bare_names(&report.unresolved_imports), ["a/nope"]);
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
        (r#"{ "name": "a" }"#, "a/native"),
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
                ("packages/a/native.node", ""),
                ("packages/a/types.d.ts", ""),
                ("packages/a/dist/generated.js", ""),
                ("packages/a/src/nested/source.css", ""),
            ],
        );
        assert_eq!(report, Report::default(), "{a} {specifier}");
    }
}

#[test]
fn relative_imports_of_existing_files_are_resolved() {
    for specifier in [
        "../styles.css",
        "../data",
        "../native",
        "../dist/generated.js",
        "../dist/generated",
        "../dist",
        "../sub",
    ] {
        let report = report(
            r#"{ "name": "a", "main": "src/index.ts" }"#,
            "import \"a\";\n",
            &[
                (
                    "packages/a/src/index.ts",
                    &format!("import \"{specifier}\";\n"),
                ),
                ("packages/a/styles.css", ""),
                ("packages/a/data.json", "{}"),
                ("packages/a/native.node", ""),
                ("packages/a/dist/generated.js", ""),
                ("packages/a/dist/index.js", ""),
                ("packages/a/sub/package.json", "{}"),
            ],
        );
        assert_eq!(report, Report::default(), "{specifier}");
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
    assert_eq!(bare_names(&report.unused_exports), ["s"]);
    assert_eq!(
        bare_names(&report.unresolved_imports),
        ["a/src/internal/secret"]
    );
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
    assert_eq!(bare_names(&report.unused_exports), ["v"]);
    assert_eq!(bare_names(&report.unlisted_dependencies), ["undeclared"]);
    assert_eq!(
        bare_names(&report.unresolved_imports),
        ["#lib/private/c", "#gone", "#loop", "#nope"]
    );
    assert_eq!(bare_names(&report.unused_dependencies), ["unused", "a"]);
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
    assert_eq!(bare_names(&report.unused_exports), ["y"]);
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

#[test]
fn shared_config_places_output_in_each_package() {
    let report = report(
        r#"{ "name": "a", "main": "out/m.js" }"#,
        "import { x } from \"a\";\nx;\n",
        &[
            (
                "tsconfig.base.json",
                r#"{ "compilerOptions": { "outDir": "${configDir}/out", "rootDir": "${configDir}/lib" } }"#,
            ),
            (
                "packages/a/tsconfig.json",
                r#"{ "extends": "../../tsconfig.base.json" }"#,
            ),
            ("packages/a/lib/m.ts", "export const x = 1;\n"),
        ],
    );
    assert_eq!(report, Report::default());
}

#[test]
fn stylesheets_load_modules_and_packages() {
    let report = analyze_app(
        r#"{ "name": "app", "main": "src/main.ts",
            "dependencies": { "a": "1", "b": "1", "c": "1", "d": "1", "example.com": "1" } }"#,
        &[
            ("src/main.ts", "import \"./css/main.css\";\n"),
            (
                "src/css/main.css",
                r#"@import url("a/x.css"); @import url(b); @plugin 'c';
                @plugin "./plugin.js"; @plugin "../gone"; @config "../theme";
                @import url(https://example.com/x.css); @import url(./other.css);"#,
            ),
            ("src/css/other.css", ""),
            (
                "src/css/plugin.ts",
                "import \"d\";\nexport default 1;\nexport const x = 1;\n",
            ),
            ("src/theme.ts", "export default {};\n"),
            ("src/unused.ts", ""),
        ],
    );
    assert_eq!(unused_files(&report), ["unused.ts"]);
    assert_eq!(report.unused_exports, []);
    assert_eq!(bare_names(&report.unused_dependencies), ["example.com"]);
    assert_eq!(report.unresolved_imports, []);
}

fn hidden_files_report(manifest: &str, entries: &str) -> Report {
    let dir = tempfile::tempdir().unwrap();
    // A hidden directory above the package doesn't make its files hidden.
    let root = dir.path().join(".worktree");
    write_files(
        &root,
        &[
            ("package.json", r#"{ "workspaces": ["app"] }"#),
            ("app/package.json", manifest),
            ("app/main.ts", ""),
            ("app/unused.ts", ""),
            (
                "app/.storybook/main.ts",
                "import \"sb\";\nimport \"unlisted\";\nimport \"./gone\";\nimport \"./helper\";\n",
            ),
            ("app/.storybook/helper.ts", "export const x = 1;\n"),
            ("app/.storybook/other.ts", "import \"other\";\n"),
            ("app/.storybook/broken.ts", "let = = ;\n"),
            ("app/.storybook/env.d.ts", "import \"other\";\n"),
            ("app/.storybook/style.css", "@import \"other\";\n"),
            ("app/tests/.setup.ts", "import \"other\";\n"),
            ("app/.git/hook.ts", "import \"other\";\n"),
        ],
    );
    let config = toml::from_str(&format!("[package.app]\nentries = {entries}\n")).unwrap();
    let workspace = Workspace::load(&root, &config).unwrap();
    assert!(
        !workspace.packages[0]
            .files
            .contains(&workspace.root.join("app/.git/hook.ts"))
    );
    analyze(&workspace).unwrap()
}

#[test]
fn unreached_hidden_files_change_nothing() {
    for main in [
        r#""main": "main.ts""#,
        r#""exports": { ".": "./main.ts", "./tests/*": "./tests/*.ts", "./any/*": "./*/main.ts" }"#,
    ] {
        let manifest = format!(
            r#"{{ "name": "app", {main}, "devDependencies": {{ "sb": "1", "other": "1" }} }}"#
        );
        let report = hidden_files_report(&manifest, "[]");

        assert_eq!(unused_files(&report), ["unused.ts"]);
        assert_eq!(bare_names(&report.unused_dependencies), ["other", "sb"]);
        assert_eq!(report.unlisted_dependencies, []);
        assert_eq!(report.unresolved_imports, []);
    }
}

#[test]
fn reached_hidden_files_are_analyzed() {
    for (main, entries) in [
        (r#""main": "main.ts""#, r#"[".storybook/main.ts"]"#),
        (
            r#""exports": { ".": "./main.ts", "./sb": "./.storybook/main.ts" }"#,
            "[]",
        ),
        (
            r#""exports": { ".": "./main.ts", "./sb/*": "./.storybook/m*.ts" }"#,
            "[]",
        ),
    ] {
        let manifest = format!(
            r#"{{ "name": "app", {main}, "devDependencies": {{ "sb": "1", "other": "1" }} }}"#
        );
        let report = hidden_files_report(&manifest, entries);

        assert_eq!(unused_files(&report), ["unused.ts"], "{main}");
        assert_eq!(names(&report.unused_exports), ["helper.ts:x"]);
        assert_eq!(bare_names(&report.unused_dependencies), ["other"]);
        assert_eq!(bare_names(&report.unlisted_dependencies), ["unlisted"]);
        assert_eq!(bare_names(&report.unresolved_imports), ["./gone"]);
    }
}

const CONDITIONS: &[(&str, &str)] = &[
    (
        "packages/a/src/n.ts",
        "export const x = 1;\nexport const unusedN = 1;\n",
    ),
    (
        "packages/a/src/b.ts",
        "export * from \"./impl.js\";\nexport const unusedB = 1;\n",
    ),
    (
        "packages/a/src/impl.ts",
        "export const x = 1;\nexport const unusedImpl = 1;\n",
    ),
    ("packages/a/src/unnamed.ts", ""),
];

#[test]
fn every_condition_is_reached() {
    for a in [
        r#"{ "name": "a", "exports": { "node": "./src/n.ts", "browser": "./src/b.ts" } }"#,
        r#"{ "name": "a", "exports": { ".": { "node": "./dist/n.js", "browser": "./dist/b.js" } } }"#,
        r#"{ "name": "a", "exports": { ".": { "import": { "node": "./src/n.ts", "default": "./src/b.ts" } } } }"#,
        r#"{ "name": "a", "exports": { ".": [{ "node": "./src/n.ts" }, "./src/b.ts"] } }"#,
        r#"{ "name": "a", "main": "./src/n.ts", "exports": { ".": "./src/b.ts" } }"#,
        r#"{ "name": "a", "main": "./src/n.ts", "module": "./src/b.ts" }"#,
    ] {
        let report = report(a, "import { x } from \"a\";\nx;\n", CONDITIONS);
        assert_eq!(unused_files(&report), ["unnamed.ts"], "{a}");
        assert_eq!(
            bare_names(&report.unused_exports),
            ["unusedB", "unusedImpl", "unusedN"],
            "{a}"
        );
    }
}

#[test]
fn every_condition_of_a_subpath_is_an_entry() {
    let report = report(
        r#"{ "name": "a", "exports": {
            "./one": { "node": "./src/n.ts", "browser": "./src/b.ts" },
            "./any/*": { "node": "./src/node/*.ts", "browser": "./src/browser/*.ts" }
        } }"#,
        "",
        &[
            CONDITIONS,
            &[
                ("packages/a/src/node/p.ts", "export const pn = 1;\n"),
                ("packages/a/src/browser/p.ts", "export const pb = 1;\n"),
            ],
        ]
        .concat(),
    );
    assert_eq!(unused_files(&report), ["unnamed.ts"]);
    assert_eq!(
        bare_names(&report.unused_exports),
        ["unusedB", "pb", "x", "unusedImpl", "x", "unusedN", "pn"]
    );
}

#[test]
fn every_condition_of_a_subpath_import_is_reached() {
    for db in [
        r#"{ "node": "./src/n.ts", "browser": "./src/b.ts" }"#,
        r#"[{ "node": "./dist/n.js" }, "./dist/b.js"]"#,
    ] {
        for index in [
            "import { x } from \"#db\";\nx;\n",
            "export { x } from \"#db\";\n",
            "export * from \"#db\";\n",
        ] {
            let report = report(
                &format!(
                    r##"{{ "name": "a", "main": "./src/index.ts", "imports": {{ "#db": {db} }} }}"##
                ),
                "import { x } from \"a\";\nx;\n",
                &[CONDITIONS, &[("packages/a/src/index.ts", index)]].concat(),
            );
            assert_eq!(unused_files(&report), ["unnamed.ts"], "{db} {index}");
            assert_eq!(
                bare_names(&report.unused_exports),
                ["unusedB", "unusedImpl", "unusedN"],
                "{db} {index}"
            );
        }
    }
}

#[test]
fn subpath_import_of_a_module_or_a_package() {
    let report = report(
        r##"{
            "name": "a",
            "main": "./src/index.ts",
            "dependencies": { "b": "*" },
            "imports": { "#db": { "node": "b", "default": "./src/n.ts" } }
        }"##,
        "export const x = 1;\nexport const unusedMain = 1;\n",
        &[
            CONDITIONS,
            &[(
                "packages/a/src/index.ts",
                "import { x } from \"#db\";\nx;\n",
            )],
        ]
        .concat(),
    );
    assert_eq!(unused_files(&report), ["b.ts", "impl.ts", "unnamed.ts"]);
    assert_eq!(
        bare_names(&report.unused_exports),
        ["unusedN", "unusedMain"]
    );
}

#[test]
fn declaration_does_not_stand_in_for_code() {
    for a in [
        r#"{ "name": "a", "exports": { "types": "./types.d.ts", "node": "./src/n.ts", "browser": "./src/b.ts" } }"#,
        r#"{ "name": "a", "main": "./src/n.ts", "module": "./src/b.ts", "types": "./types.d.ts" }"#,
    ] {
        let report = report(
            a,
            "import { x } from \"a\";\nx;\n",
            &[
                CONDITIONS,
                &[(
                    "packages/a/types.d.ts",
                    "export * from \"./src/declared.js\";\n",
                )],
                &[("packages/a/src/declared.ts", "export const x = 1;\n")],
            ]
            .concat(),
        );
        assert_eq!(unused_files(&report), ["unnamed.ts"], "{a}");
        assert_eq!(
            bare_names(&report.unused_exports),
            ["unusedB", "x", "unusedImpl", "unusedN"],
            "{a}"
        );
    }
}

#[test]
fn index_stands_in_for_a_missing_main() {
    for (fields, unused) in [
        (r#""main": "./src/n.ts""#, &["index.ts"][..]),
        (r#""main": "./src/gone.ts""#, &["n.ts"]),
        (r#""types": "./types.d.ts""#, &["n.ts"]),
        (r#""module": "./src/n.ts""#, &[]),
    ] {
        let report = report(
            &format!(r#"{{ "name": "a", {fields} }}"#),
            "import \"a\";\n",
            &[
                ("packages/a/index.ts", ""),
                ("packages/a/types.d.ts", ""),
                ("packages/a/src/n.ts", ""),
            ],
        );
        assert_eq!(unused_files(&report), unused, "{fields}");
    }
}

#[test]
fn unused_dependencies_are_located_in_their_section() {
    for (manifest, expected) in [
        (
            r#"{
 "name": "app",
 "nested": { "devDependencies": {
  "vite": "1" } },
 "peerDependencies": {
  "eslint": "1"
 },
 "scripts": {
  "vite": "echo hi"
 },
 "devDependencies": {
  "eslint": "1",
  "vite": "1"
 },
 "dependencies": {
  "@x\/\u0061": "1", "æ": "1",
  "vite": "1"
 }
}"#,
            &[("eslint", 12), ("vite", 13), ("@x/a", 16), ("æ", 16)][..],
        ),
        (
            r#"{"name":"app","dependencies":{"a":"1","b":"1"}}"#,
            &[("a", 1), ("b", 1)],
        ),
        (
            "{\"name\":\"app\",\r\n\"dependencies\":\r\n{\"a\"\r\n:\"1\"}}",
            &[("a", 3)],
        ),
    ] {
        let report = analyze_app(manifest, &[("src/main.ts", "")]);
        let lines: Vec<_> = report
            .unused_dependencies
            .iter()
            .map(|d| (d.name.as_str(), d.line))
            .collect();
        assert_eq!(lines, expected, "{manifest}");
    }
}

#[test]
fn only_reachable_files_are_parsed() {
    let report = analyze_app(
        r#"{ "name": "app" }"#,
        &[
            ("src/main.ts", "import \"./used.js\";\n"),
            ("src/used.ts", ""),
            ("src/broken.js", "import \"./behind.js\";\nlet = = ;\n"),
            ("src/behind.js", "let = = ;\n"),
        ],
    );
    assert_eq!(unused_files(&report), ["behind.js", "broken.js"]);
    assert_eq!(
        Report {
            unused_files: vec![],
            ..report
        },
        Report::default()
    );
}

#[test]
fn first_reachable_file_that_does_not_parse_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    write_files(
        dir.path(),
        &[
            ("package.json", r#"{ "workspaces": ["a"] }"#),
            ("a/package.json", r#"{ "name": "a", "main": "main.ts" }"#),
            (
                "a/main.ts",
                "import \"./z.js\";\nimport \"./y.js\";\nimport \"./x.js\";\n",
            ),
            ("a/a.ts", "let = = ;\n"),
            ("a/x.ts", "import \"./a.js\";\n"),
            ("a/y.ts", "let = = ;\n"),
            ("a/z.ts", "let = = ;\n"),
        ],
    );
    let workspace = Workspace::load(dir.path(), &Config::default()).unwrap();
    for _ in 0..10 {
        let error = analyze(&workspace).unwrap_err().to_string();
        assert!(error.contains("a/y.ts: parse error"), "{error}");
    }
}
