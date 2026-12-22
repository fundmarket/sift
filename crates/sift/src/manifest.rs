use jsonc_parser::CollectOptions;
use jsonc_parser::ParseOptions;
use jsonc_parser::common::Ranged;
use jsonc_parser::parse_to_ast;
use std::collections::HashMap;

/// The line each of `dependencies` and `devDependencies` is declared on in the
/// text of a `package.json`; the first, for one in both.
pub fn dependency_lines(text: &str) -> HashMap<String, u32> {
    let manifest = parse_to_ast(text, &CollectOptions::default(), &ParseOptions::default())
        .ok()
        .and_then(|parsed| parsed.value);
    let mut lines = HashMap::new();
    let sections = manifest
        .iter()
        .filter_map(|m| m.as_object())
        .flat_map(|m| &m.properties)
        .filter(|p| matches!(p.name.as_str(), "dependencies" | "devDependencies"))
        .filter_map(|p| p.value.as_object());
    for dependency in sections.flat_map(|s| &s.properties) {
        let line = text[..dependency.start()].matches('\n').count() as u32 + 1;
        lines
            .entry(dependency.name.as_str().to_string())
            .or_insert(line);
    }
    lines
}
