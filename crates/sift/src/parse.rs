use anyhow::Context;
use anyhow::bail;
use oxc_allocator::Allocator;
use oxc_ast::ast::Program;
use oxc_parser::Parser;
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
    /// Every module this one depends on: imports, re-exports and dynamic imports.
    pub requests: Vec<Request>,
    /// Bindings taken from other modules.
    pub uses: Vec<Use>,
    /// Bindings declared here and exported.
    pub exports: Vec<Export>,
    /// `export { a as b } from "x"` and `export * as ns from "x"`.
    pub reexports: Vec<ReExport>,
    /// `export * from "x"`.
    pub stars: Vec<String>,
}

#[derive(Debug)]
pub struct Request {
    pub specifier: String,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    Named(String),
    /// A namespace import or a dynamic import: every export may be used.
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

    let lines = LineIndex::new(source);
    let record = &parsed.module_record;
    let mut facts = ModuleFacts::default();

    for (specifier, requested) in &record.requested_modules {
        for r in requested {
            facts.requests.push(Request {
                specifier: specifier.to_string(),
                line: lines.line(r.span),
            });
        }
    }
    for dynamic in &record.dynamic_imports {
        let text =
            &source[dynamic.module_request.start as usize..dynamic.module_request.end as usize];
        if let Some(specifier) = string_literal(text) {
            facts.requests.push(Request {
                specifier: specifier.to_string(),
                line: lines.line(dynamic.span),
            });
            facts.uses.push(Use {
                specifier: specifier.to_string(),
                binding: Binding::All,
            });
        }
    }
    facts.requests.sort_by_key(|r| r.line);

    for import in &record.import_entries {
        let binding = match &import.import_name {
            ImportImportName::Name(name) => Binding::Named(name.name.to_string()),
            ImportImportName::Default(_) => Binding::Named("default".to_string()),
            ImportImportName::NamespaceObject => Binding::All,
            // A source phase import binds the module's source, not its exports.
            ImportImportName::Source(_) => continue,
        };
        facts.uses.push(Use {
            specifier: import.module_request.name.to_string(),
            binding,
        });
    }

    let entries = record
        .local_export_entries
        .iter()
        .chain(&record.indirect_export_entries)
        .chain(&record.star_export_entries);
    let local_uses = LocalUses::new(&parsed.program, record);
    for entry in entries {
        let line = lines.line(entry.span);
        match &entry.module_request {
            None => {
                let Some(name) = export_name(entry) else {
                    continue;
                };
                let used_in_file = entry
                    .local_name
                    .name()
                    .is_some_and(|local| local_uses.is_used(local.as_str()));
                facts.exports.push(Export {
                    name,
                    line,
                    used_in_file,
                });
            }
            Some(request) => {
                let specifier = request.name.to_string();
                match &entry.import_name {
                    ExportImportName::AllButDefault => facts.stars.push(specifier),
                    ExportImportName::All => {
                        if let Some(name) = export_name(entry) {
                            facts.reexports.push(ReExport {
                                name,
                                specifier,
                                binding: Binding::All,
                                line,
                            });
                        }
                    }
                    ExportImportName::Name(imported) => {
                        if let Some(name) = export_name(entry) {
                            facts.reexports.push(ReExport {
                                name,
                                specifier,
                                binding: Binding::Named(imported.name.to_string()),
                                line,
                            });
                        }
                    }
                    ExportImportName::Source(_) | ExportImportName::Null => {}
                }
            }
        }
    }

    Ok(facts)
}

fn export_name(entry: &ExportEntry<'_>) -> Option<String> {
    match &entry.export_name {
        ExportExportName::Name(name) => Some(name.name.to_string()),
        ExportExportName::Default(_) => Some("default".to_string()),
        ExportExportName::Null => None,
    }
}

fn string_literal(text: &str) -> Option<&str> {
    let text = text.trim();
    let quote = text.chars().next()?;
    if !matches!(quote, '"' | '\'' | '`') || !text.ends_with(quote) || text.len() < 2 {
        return None;
    }
    let inner = &text[1..text.len() - 1];
    (quote != '`' || !inner.contains("${")).then_some(inner)
}

/// Which top-level bindings are referenced outside the export statements that
/// export them. A reference inside its own export statement (recursion, or
/// `export type X = z.infer<typeof X>` beside `export const X`) is not a use.
struct LocalUses {
    used: HashMap<String, bool>,
}

impl LocalUses {
    fn new(program: &Program<'_>, record: &ModuleRecord<'_>) -> Self {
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

        let semantic = SemanticBuilder::new()
            .with_build_nodes(true)
            .build(program)
            .semantic;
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
}
