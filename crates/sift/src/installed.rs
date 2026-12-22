use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;

const MAX_NAMES: usize = 5;

/// The manifest of `dependency` as installed for the package in `dir`: in the
/// nearest `node_modules`, as in Node.js. A package symlinked into the workspace
/// may lie outside `root`, whose `node_modules` serves it all the same.
pub fn installed_manifest(root: &Path, dir: &Path, dependency: &str) -> Option<PathBuf> {
    dir.ancestors()
        .chain([root])
        .map(|d| d.join("node_modules").join(dependency).join("package.json"))
        .find(|p| p.is_file())
}

/// A line saying what sift can't tell without `missing`, if there are any.
pub fn missing_warning(missing: &BTreeSet<&str>) -> Option<String> {
    let (subject, whose) = match missing.len() {
        0 => return None,
        1 => ("1 declared dependency is".to_string(), "its"),
        n => (format!("{n} declared dependencies are"), "their"),
    };
    let mut names: Vec<&str> = missing.iter().copied().take(MAX_NAMES).collect();
    if missing.len() > MAX_NAMES {
        names.push("…");
    }
    Some(format!(
        "{subject} not installed, so uses of {whose} commands in scripts may be missed: {}",
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_caps_the_names() {
        let warning = |names: &[&str]| missing_warning(&names.iter().copied().collect());

        assert_eq!(warning(&[]), None);
        assert_eq!(
            warning(&["a"]).unwrap(),
            "1 declared dependency is not installed, so uses of its commands in scripts may be missed: a"
        );
        assert!(
            warning(&["a", "b", "c", "d", "e"])
                .unwrap()
                .ends_with(": a, b, c, d, e")
        );
        let capped = warning(&["a", "b", "c", "d", "e", "f"]).unwrap();
        assert!(capped.starts_with("6 declared dependencies are not installed"));
        assert!(capped.ends_with(": a, b, c, d, e, …"), "{capped}");
    }
}
