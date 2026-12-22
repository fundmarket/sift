use crate::specifier::is_bare;
use anyhow::Context;
use anyhow::bail;
use oxc_allocator::Allocator;
use oxc_ast::AstKind;
use oxc_ast::ast::CallExpression;
use oxc_ast::ast::Expression;
use oxc_ast::ast::NewExpression;
use oxc_ast::ast::Program;
use oxc_parser::Parser;
use oxc_semantic::Semantic;
use oxc_semantic::SemanticBuilder;
use oxc_span::GetSpan;
use oxc_span::SourceType;
use oxc_span::Span;
use oxc_syntax::module_record::ExportEntry;
use oxc_syntax::module_record::ExportExportName;
use oxc_syntax::module_record::ExportImportName;
use oxc_syntax::module_record::ExportLocalName;
use oxc_syntax::module_record::ImportImportName;
use oxc_syntax::module_record::ModuleRecord;
use std::collections::HashMap;
use std::path::Path;

/// What a module imports and exports, as far as the module graph is concerned.
#[derive(Debug, Default)]
pub struct ModuleFacts {
    /// Every module this one depends on: imports, re-exports, dynamic imports,
    /// `require`, `require.resolve` and `/// <reference path />`.
    pub requests: Vec<Request>,
    /// Packages named only for their types: `import("x").T` and
    /// `/// <reference types="x" />`. `@types/x` satisfies these on its own.
    pub type_requests: Vec<Request>,
    /// Relative paths in `new URL("x", import.meta.url)`. They need not name a
    /// module, or exist.
    pub urls: Vec<String>,
    /// Bindings taken from other modules.
    pub uses: Vec<Use>,
    /// Bindings declared here and exported.
    pub exports: Vec<Export>,
    /// `export { a as b } from "x"` and `export * as ns from "x"`.
    pub reexports: Vec<ReExport>,
    /// `export * from "x"`.
    pub stars: Vec<String>,
}

impl ModuleFacts {
    fn request_all(&mut self, specifier: String, line: u32) {
        self.uses.push(Use {
            specifier: specifier.clone(),
            binding: Binding::All,
        });
        self.requests.push(Request { specifier, line });
    }

    fn request_types(&mut self, specifier: String, line: u32) {
        if is_bare(&specifier) {
            self.type_requests.push(Request { specifier, line });
        } else {
            self.request_all(specifier, line);
        }
    }
}

#[derive(Debug)]
pub struct Request {
    pub specifier: String,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    Named(String),
    /// Taken as a whole, by a namespace import, a dynamic import or `require`:
    /// every export may be used.
    All,
}

#[derive(Debug)]
pub struct Use {
    pub specifier: String,
    pub binding: Binding,
}

#[derive(Debug)]
pub struct Export {
    pub name: String,
    pub line: u32,
    /// Referenced in this module outside its own export statement.
    pub used_in_file: bool,
}

#[derive(Debug)]
pub struct ReExport {
    pub name: String,
    pub specifier: String,
    pub binding: Binding,
    pub line: u32,
}

pub fn parse_file(path: &Path) -> anyhow::Result<ModuleFacts> {
    let source =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse_source(path, &source)
}

pub fn parse_source(path: &Path, source: &str) -> anyhow::Result<ModuleFacts> {
    let source_type =
        SourceType::from_path(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if parsed.diagnostics.has_errors() {
        let first = parsed
            .diagnostics
            .errors()
            .next()
            .map_or_default(|d| d.to_string());
        bail!("{}: parse error: {first}", path.display());
    }

    let program = &parsed.program;
    let record = &parsed.module_record;
    let semantic = SemanticBuilder::new()
        .with_build_nodes(true)
        .build(program)
        .semantic;
    let lines = LineIndex::new(source);

    let mut facts = ModuleFacts::default();
    facts.requests.extend(static_requests(record, &lines));
    collect_directives(program, &lines, &mut facts);
    collect_syntax(&semantic, &lines, &mut facts);
    facts.requests.sort_by_key(|r| r.line);
    facts.type_requests.sort_by_key(|r| r.line);
    facts.uses.extend(imported_bindings(record));
    collect_exports(record, &semantic, &lines, &mut facts);
    Ok(facts)
}

/// The modules named by `import` and `export … from` statements.
fn static_requests(record: &ModuleRecord<'_>, lines: &LineIndex) -> impl Iterator<Item = Request> {
    record
        .requested_modules
        .iter()
        .flat_map(|(specifier, requested)| {
            requested.iter().map(|r| Request {
                specifier: specifier.to_string(),
                line: lines.line(r.span),
            })
        })
}

fn collect_directives(program: &Program<'_>, lines: &LineIndex, facts: &mut ModuleFacts) {
    for (specifier, span) in reference_paths(program) {
        facts.request_all(specifier, lines.line(span));
    }
    for (specifier, span) in reference_types(program) {
        facts.request_types(specifier, lines.line(span));
    }
}

/// Collects the modules named by expressions, types and `import x = require()`,
/// none of which are in the module record as static imports.
fn collect_syntax(semantic: &Semantic<'_>, lines: &LineIndex, facts: &mut ModuleFacts) {
    for node in semantic.nodes().iter() {
        match node.kind() {
            AstKind::ImportExpression(import) => {
                if let Some(specifier) = literal(&import.source) {
                    facts.request_all(specifier.to_string(), lines.line(import.span));
                }
            }
            AstKind::CallExpression(call) => {
                if let Some(specifier) = required(call, semantic) {
                    facts.request_all(specifier.to_string(), lines.line(call.span));
                }
            }
            AstKind::TSExternalModuleReference(reference) => {
                if let Some(specifier) = reference.expression.value.as_str() {
                    facts.request_all(specifier.to_string(), lines.line(reference.span));
                }
            }
            AstKind::TSImportType(import) => {
                if let Some(specifier) = import.source.value.as_str() {
                    facts.request_types(specifier.to_string(), lines.line(import.span));
                }
            }
            AstKind::NewExpression(new) => facts.urls.extend(module_url(new)),
            _ => {}
        }
    }
}

/// The bindings `import` statements take from other modules.
fn imported_bindings(record: &ModuleRecord<'_>) -> impl Iterator<Item = Use> {
    record.import_entries.iter().filter_map(|import| {
        let binding = match &import.import_name {
            ImportImportName::Name(name) => Binding::Named(name.name.to_string()),
            ImportImportName::Default(_) => Binding::Named("default".to_string()),
            ImportImportName::NamespaceObject => Binding::All,
            // A source phase import binds the module's source, not its exports.
            ImportImportName::Source(_) => return None,
        };
        Some(Use {
            specifier: import.module_request.name.to_string(),
            binding,
        })
    })
}

fn collect_exports(
    record: &ModuleRecord<'_>,
    semantic: &Semantic<'_>,
    lines: &LineIndex,
    facts: &mut ModuleFacts,
) {
    let entries = record
        .local_export_entries
        .iter()
        .chain(&record.indirect_export_entries)
        .chain(&record.star_export_entries);
    let local_uses = LocalUses::new(semantic, record);
    for entry in entries {
        let line = lines.line(entry.span);
        match &entry.module_request {
            None => facts.exports.extend(local_export(entry, line, &local_uses)),
            Some(request) => {
                let specifier = request.name.to_string();
                if matches!(entry.import_name, ExportImportName::AllButDefault) {
                    facts.stars.push(specifier);
                } else {
                    facts.reexports.extend(reexport(entry, specifier, line));
                }
            }
        }
    }
}

fn local_export(entry: &ExportEntry<'_>, line: u32, local_uses: &LocalUses) -> Option<Export> {
    Some(Export {
        name: export_name(entry)?,
        line,
        used_in_file: entry
            .local_name
            .name()
            .is_some_and(|local| local_uses.is_used(local.as_str())),
    })
}

fn reexport(entry: &ExportEntry<'_>, specifier: String, line: u32) -> Option<ReExport> {
    let binding = match &entry.import_name {
        ExportImportName::Name(imported) => Binding::Named(imported.name.to_string()),
        ExportImportName::All => Binding::All,
        ExportImportName::AllButDefault | ExportImportName::Source(_) | ExportImportName::Null => {
            return None;
        }
    };
    Some(ReExport {
        name: export_name(entry)?,
        specifier,
        binding,
        line,
    })
}

fn export_name(entry: &ExportEntry<'_>) -> Option<String> {
    match &entry.export_name {
        ExportExportName::Name(name) => Some(name.name.to_string()),
        ExportExportName::Default(_) => Some("default".to_string()),
        ExportExportName::Null => None,
    }
}

/// `x` in `require("x")` and `require.resolve("x")`, unless `require` is a
/// binding of the module's own.
fn required<'a>(call: &CallExpression<'a>, semantic: &Semantic<'a>) -> Option<&'a str> {
    let callee = match call.callee.get_member_expr() {
        Some(member) if member.static_property_name()? == "resolve" => member.object(),
        Some(_) => return None,
        None => &call.callee,
    };
    if !is_global_require(callee, semantic) {
        return None;
    }
    literal(call.arguments.first()?.as_expression()?)
}

fn is_global_require(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::Identifier(identifier) = expression.get_inner_expression() else {
        return false;
    };
    if identifier.name != "require" {
        return false;
    }
    let scoping = semantic.scoping();
    // `declare const require: …` describes the global rather than shadowing it.
    identifier.reference_id.get().is_some_and(|id| {
        scoping
            .get_reference(id)
            .symbol_id()
            .is_none_or(|symbol| scoping.symbol_flags(symbol).is_ambient())
    })
}

/// `./x` in `new URL("x", import.meta.url)`.
fn module_url(new: &NewExpression<'_>) -> Option<String> {
    let [path, base] = new.arguments.as_slice() else {
        return None;
    };
    let base = base
        .as_expression()?
        .get_inner_expression()
        .as_member_expression()?;
    let is_module_url = new.callee.is_specific_id("URL")
        && matches!(base.object(), Expression::ImportMeta(_))
        && base.static_property_name().is_some_and(|p| p == "url");
    let path = literal(path.as_expression()?)?;
    (is_module_url && !is_absolute_url(path)).then(|| file_relative(path))
}

/// Whether a URL has a scheme (`https:`, `data:`) or a host (`//cdn.example`).
fn is_absolute_url(url: &str) -> bool {
    url.starts_with("//")
        || url.split_once(':').is_some_and(|(scheme, _)| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        })
}

/// Spells a path that is relative with or without a leading `./` as a relative
/// import specifier.
fn file_relative(path: &str) -> String {
    if path.starts_with(['.', '/']) {
        path.to_string()
    } else {
        format!("./{path}")
    }
}

fn literal<'a>(expression: &Expression<'a>) -> Option<&'a str> {
    match expression.get_inner_expression() {
        Expression::StringLiteral(s) => s.value.as_str(),
        Expression::TemplateLiteral(t) => t.single_quasi()?.as_str(),
        _ => None,
    }
}

fn reference_paths(program: &Program<'_>) -> impl Iterator<Item = (String, Span)> {
    reference_directives(program, "path")
        .map(|(path, span)| (file_relative(&path.replace('\\', "/")), span))
}

fn reference_types(program: &Program<'_>) -> impl Iterator<Item = (String, Span)> {
    reference_directives(program, "types").map(|(name, span)| (name.to_string(), span))
}

/// The values of `attribute` in the `/// <reference … />` comments above the
/// first statement; TypeScript ignores them anywhere else.
fn reference_directives<'a>(
    program: &Program<'a>,
    attribute: &'static str,
) -> impl Iterator<Item = (&'a str, Span)> {
    let source = program.source_text;
    let code_start = program
        .directives
        .first()
        .map(GetSpan::span)
        .or_else(|| program.body.first().map(GetSpan::span))
        .map_or(u32::MAX, |s| s.start);
    program
        .comments
        .iter()
        .map(|c| c.span)
        .take_while(move |span| span.start < code_start)
        .filter_map(move |span| {
            let attributes = source[span.start as usize..span.end as usize]
                .strip_prefix("///")?
                .trim_start()
                .strip_prefix("<reference")?;
            let (attributes, _) = attributes.rsplit_once("/>")?;
            attribute_value(attributes, attribute).map(|value| (value, span))
        })
}

/// `x` for `name` in ` other="y" name="x" `.
fn attribute_value<'a>(mut attributes: &'a str, name: &str) -> Option<&'a str> {
    loop {
        let (key, rest) = attributes.split_once('=')?;
        let rest = rest.trim_start();
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, rest) = rest[1..].split_once(quote)?;
        if key.trim() == name {
            return Some(value.trim());
        }
        attributes = rest;
    }
}

/// Which top-level bindings are referenced outside the export statements that
/// export them. A reference inside its own export statement (recursion, or
/// `export type X = z.infer<typeof X>` beside `export const X`) is not a use.
struct LocalUses {
    used: HashMap<String, bool>,
}

impl LocalUses {
    fn new(semantic: &Semantic<'_>, record: &ModuleRecord<'_>) -> Self {
        let mut own_statements: HashMap<&str, Vec<Span>> = HashMap::new();
        for entry in &record.local_export_entries {
            if let ExportLocalName::Name(name) | ExportLocalName::Default(name) = &entry.local_name
            {
                own_statements
                    .entry(name.name.as_str())
                    .or_default()
                    .push(entry.statement_span);
            }
        }

        let scoping = semantic.scoping();
        let nodes = semantic.nodes();

        let mut used = HashMap::new();
        for (name, statements) in own_statements {
            let Some(symbol) = scoping.get_root_binding(name.into()) else {
                continue;
            };
            let is_used = scoping
                .get_resolved_reference_ids(symbol)
                .iter()
                .map(|&id| nodes.get_node(scoping.get_reference(id).node_id()).span())
                .any(|span| !statements.iter().any(|s| s.contains_inclusive(span)));
            used.insert(name.to_string(), is_used);
        }
        Self { used }
    }

    fn is_used(&self, name: &str) -> bool {
        self.used.get(name).copied().unwrap_or(false)
    }
}

struct LineIndex {
    starts: Vec<u32>,
}

impl LineIndex {
    fn new(source: &str) -> Self {
        let starts = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(i, _)| i as u32 + 1))
            .collect();
        Self { starts }
    }

    fn line(&self, span: Span) -> u32 {
        self.starts.partition_point(|&s| s <= span.start) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(source: &str) -> ModuleFacts {
        parse_source(Path::new("mod.ts"), source).unwrap()
    }

    fn export<'a>(facts: &'a ModuleFacts, name: &str) -> &'a Export {
        facts.exports.iter().find(|e| e.name == name).unwrap()
    }

    #[test]
    fn export_used_in_its_own_file() {
        let f = facts("export const a = 1;\nexport const b = a + 1;\n");
        assert!(export(&f, "a").used_in_file);
        assert!(!export(&f, "b").used_in_file);
        assert_eq!(export(&f, "b").line, 2);
    }

    #[test]
    fn export_list_is_not_a_use() {
        let f = facts("const a = 1;\nexport { a };\nexport default a;\n");
        assert!(!export(&f, "a").used_in_file);
        assert!(!export(&f, "default").used_in_file);
    }

    #[test]
    fn schema_and_inferred_type_of_the_same_name() {
        let f = facts(
            "import { z } from \"zod\";\nexport const X = z.string();\nexport type X = z.infer<typeof X>;\n",
        );
        assert!(!export(&f, "X").used_in_file);
    }

    #[test]
    fn recursion_is_not_a_use() {
        let f = facts("export function f(n: number): number { return n ? f(n - 1) : 0; }\n");
        assert!(!export(&f, "f").used_in_file);
    }

    #[test]
    fn imports_and_reexports() {
        let f = facts(
            "import d, { a as b } from \"./a.js\";\nimport * as ns from \"./ns.js\";\nimport \"./side.js\";\nexport { c } from \"./c.js\";\nexport * from \"./star.js\";\nexport * as all from \"./all.js\";\nconst x = import(\"./lazy.js\");\n",
        );
        let uses: Vec<_> = f
            .uses
            .iter()
            .map(|u| (u.specifier.as_str(), u.binding.clone()))
            .collect();
        assert!(uses.contains(&("./a.js", Binding::Named("default".into()))));
        assert!(uses.contains(&("./a.js", Binding::Named("a".into()))));
        assert!(uses.contains(&("./ns.js", Binding::All)));
        assert!(uses.contains(&("./lazy.js", Binding::All)));
        assert_eq!(f.stars, ["./star.js"]);
        assert!(
            f.reexports
                .iter()
                .any(|r| r.name == "c" && r.binding == Binding::Named("c".into()))
        );
        assert!(
            f.reexports
                .iter()
                .any(|r| r.name == "all" && r.binding == Binding::All)
        );
        let requested: Vec<_> = f.requests.iter().map(|r| r.specifier.as_str()).collect();
        for s in [
            "./a.js",
            "./ns.js",
            "./side.js",
            "./c.js",
            "./star.js",
            "./all.js",
            "./lazy.js",
        ] {
            assert!(requested.contains(&s), "{s} missing");
        }
    }

    #[test]
    fn source_phase_import_requests_without_using_exports() {
        let f = facts("import source wasm from \"./mod.wasm\";\n");
        assert!(f.uses.is_empty());
        assert_eq!(f.requests[0].specifier, "./mod.wasm");
    }

    fn specifiers(requests: &[Request]) -> Vec<(&str, u32)> {
        requests
            .iter()
            .map(|r| (r.specifier.as_str(), r.line))
            .collect()
    }

    fn uses_all(facts: &ModuleFacts, specifier: &str) -> bool {
        facts
            .uses
            .iter()
            .any(|u| u.specifier == specifier && u.binding == Binding::All)
    }

    #[test]
    fn dynamic_imports() {
        let f = facts(
            "import(\"./a.js\");\nimport(`./b.js`);\nf(\n  import(\"./c.json\", { with: { type: \"json\" } }),\n);\nimport((\"./d.js\" as string));\n",
        );
        assert_eq!(
            specifiers(&f.requests),
            [("./a.js", 1), ("./b.js", 2), ("./c.json", 4), ("./d.js", 6)]
        );
        assert!(uses_all(&f, "./c.json"));
    }

    #[test]
    fn computed_dynamic_imports_are_ignored() {
        let f = facts(
            "import(\"./pages/\" + n + \".js\");\nimport(\"a\" + n + \"b\");\nimport(`a` + n + `b`);\nimport(`./${n}.js`);\nimport(n);\n",
        );
        assert!(f.requests.is_empty());
        assert!(f.uses.is_empty());
    }

    #[test]
    fn require_calls() {
        let source = "const a = require(\"a\");\nfunction f() { return require(`./b.cjs`).b; }\nrequire(name);\nrequire(`./${name}`);\nrequire();\nmodule.require(\"c\");\n";
        for path in ["mod.ts", "mod.cjs", "mod.js"] {
            let f = parse_source(Path::new(path), source).unwrap();
            assert_eq!(specifiers(&f.requests), [("a", 1), ("./b.cjs", 2)]);
            assert!(uses_all(&f, "./b.cjs"));
        }
    }

    #[test]
    fn require_resolve_calls() {
        let f = facts(
            "require.resolve(\"a\");\nrequire.resolve(`./b.cjs`, { paths: [dir] });\nrequire?.resolve(\"c\");\nrequire.resolve?.(\"d\");\n(require?.resolve)(\"e\");\n(require as any).resolve!(\"f\");\nrequire[\"resolve\"](\"g\");\n",
        );
        assert_eq!(
            specifiers(&f.requests),
            [
                ("a", 1),
                ("./b.cjs", 2),
                ("c", 3),
                ("d", 4),
                ("e", 5),
                ("f", 6),
                ("g", 7)
            ]
        );
        assert!(uses_all(&f, "./b.cjs"));
    }

    #[test]
    fn other_resolve_calls_are_ignored() {
        let f = facts(
            "require.resolve.paths(\"a\");\nrequire.main(\"b\");\nrequire[resolve](\"c\");\npath.resolve(\"d\");\nmodule.require.resolve(\"e\");\nresolve(\"f\");\nrequire.resolve(\"g\" + n);\nrequire.resolve();\n",
        );
        assert!(f.requests.is_empty());
        assert!(f.uses.is_empty());
    }

    #[test]
    fn locally_bound_require_is_ignored() {
        for source in [
            "function f(require) { return require(\"a\"); }\n",
            "function require(x) {}\nrequire(\"a\");\n",
            "const require = make();\nrequire(\"a\");\n",
            "function f(require) { return require.resolve(\"a\"); }\n",
            "const require = make();\nrequire?.resolve(\"a\");\n",
            "import { createRequire } from \"node:module\";\nconst require = createRequire(import.meta.url);\nrequire(\"a\");\n",
        ] {
            let f = facts(source);
            assert!(f.requests.iter().all(|r| r.specifier != "a"), "{source}");
        }
    }

    #[test]
    fn ambient_require_is_the_global() {
        for declaration in [
            "declare const require: any;",
            "declare var require: any;",
            "declare function require(id: string): any;",
        ] {
            let f = facts(&format!(
                "{declaration}\nrequire(\"a\");\nrequire.resolve(\"b\");\n"
            ));
            assert_eq!(
                specifiers(&f.requests),
                [("a", 2), ("b", 3)],
                "{declaration}"
            );
        }
    }

    #[test]
    fn import_equals_require() {
        let f = facts(
            "import a = require(\"a\");\nexport import b = require(\"./b.js\");\nimport c = a.c;\n",
        );
        assert_eq!(specifiers(&f.requests), [("a", 1), ("./b.js", 2)]);
        assert!(uses_all(&f, "./b.js"));
    }

    #[test]
    fn import_types() {
        let f = facts(
            "type A = import(\"a\").T;\ntype B = import(\"./b.js\").B<string>;\nconst c = load<typeof import(\"./c.js\")>();\n",
        );
        assert_eq!(specifiers(&f.type_requests), [("a", 1)]);
        assert_eq!(specifiers(&f.requests), [("./b.js", 2), ("./c.js", 3)]);
        assert!(uses_all(&f, "./b.js"));
    }

    #[test]
    fn reference_directives_above_the_code() {
        let f = facts(
            "#!/usr/bin/env node\n// a comment\n/// <reference types=\"node\" />\n///<reference resolution-mode=\"import\" types='vite/client'/>\n/// <reference path=\"globals.d.ts\" />\n/// <reference path=\"..\\up.d.ts\" />\n/// <reference lib=\"dom\" />\n/// <reference types=\"unclosed\">\n// <reference types=\"two-slashes\" />\n/* /// <reference types=\"block\" /> */\nconst s = `\n/// <reference types=\"string\" />\n`;\n/// <reference types=\"late\" />\n",
        );
        assert_eq!(
            specifiers(&f.type_requests),
            [("node", 3), ("vite/client", 4)]
        );
        assert_eq!(
            specifiers(&f.requests),
            [("./globals.d.ts", 5), ("../up.d.ts", 6)]
        );
        assert!(uses_all(&f, "./globals.d.ts"));
    }

    #[test]
    fn reference_directives_without_code_or_below_a_directive() {
        let f = facts("/// <reference types=\"a\" />\n");
        assert_eq!(specifiers(&f.type_requests), [("a", 1)]);
        let f = facts("\"use strict\";\n/// <reference types=\"a\" />\nf();\n");
        assert!(f.type_requests.is_empty());
    }

    #[test]
    fn module_urls() {
        let f = facts(
            "new Worker(new URL(\"./a.ts\", import.meta.url));\nnew URL(\"b.ts\", import.meta.url);\nnew URL(`../c`, import.meta.url);\nnew URL(\".\", import.meta.url);\nnew URL(\"https://x.test/d\", import.meta.url);\nnew URL(\"//x.test/e\", import.meta.url);\nnew URL(\"data:,f\", import.meta.url);\nnew URL(\"./g.ts\", base);\nnew URL(\"./h.ts\", import.meta.env);\nnew URL(\"./i.ts\");\nnew URL(name, import.meta.url);\n",
        );
        assert_eq!(f.urls, ["./a.ts", "./b.ts", "../c", "."]);
        assert!(f.requests.is_empty());
    }
}
