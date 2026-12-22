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
/// the declaration files `*.d.ts`, nor `*` for a hidden file or directory unless
/// `target` spells out the dot.
fn star_in_target<'a>(target: &str, path: &'a str) -> Option<&'a str> {
    let start = target.find('*')?;
    let count = target.matches('*').count();
    let len = path.len().checked_sub(target.len() - count)? / count;
    let star = path.get(start..start + len)?;
    let hidden = |path: &str| path.split('/').filter(|c| c.starts_with('.')).count();
    (len > 0
        && !star.ends_with(".d")
        && hidden(path) == hidden(target)
        && target.replace('*', star) == path)
        .then_some(star)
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
    use serde_json::json;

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
        assert_eq!(star_in_target("*.ts", ".a.ts"), None);
        assert_eq!(star_in_target("src/*.ts", "src/a/.b/c.ts"), None);
        assert_eq!(star_in_target(".out/*.js", ".out/a.js"), Some("a"));
        assert_eq!(star_in_target("a*.js", "a.b.js"), Some(".b"));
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
}
