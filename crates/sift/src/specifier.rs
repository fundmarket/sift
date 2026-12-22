pub fn is_bare(specifier: &str) -> bool {
    !specifier.starts_with('.') && !specifier.starts_with('/') && !specifier.contains(':')
}

/// `@scope/name/sub` → `@scope/name`, `name/sub` → `name`.
pub fn package_name(specifier: &str) -> &str {
    let mut parts = specifier.splitn(3, '/');
    let first = parts.next().unwrap_or_default();
    let end = if first.starts_with('@') {
        parts
            .next()
            .map_or(first.len(), |second| first.len() + 1 + second.len())
    } else {
        first.len()
    };
    &specifier[..end]
}

/// `luxon` → `@types/luxon`, `@koa/router` → `@types/koa__router`.
pub fn types_package(name: &str) -> String {
    match name.strip_prefix('@') {
        Some(scoped) => format!("@types/{}", scoped.replace('/', "__")),
        None => format!("@types/{name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names() {
        assert_eq!(package_name("luxon"), "luxon");
        assert_eq!(package_name("vite/client"), "vite");
        assert_eq!(package_name("@sentry/node"), "@sentry/node");
        assert_eq!(package_name("@fundmarket/trpc/admin"), "@fundmarket/trpc");
        assert_eq!(types_package("@koa/router"), "@types/koa__router");
    }
}
