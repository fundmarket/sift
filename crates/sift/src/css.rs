use crate::quoted::quoted;

/// What a stylesheet loads, as written in it.
#[derive(Debug, PartialEq, Eq)]
pub struct Stylesheet<'a> {
    /// Stylesheets, named by `@import`.
    pub imports: Vec<&'a str>,
    /// Modules Tailwind CSS loads, named by `@plugin` and `@config`.
    pub modules: Vec<&'a str>,
}

impl<'a> Stylesheet<'a> {
    pub fn parse(text: &'a str) -> Self {
        let import = |rest| quoted(rest).map(|(value, _)| value).or_else(|| url(rest));
        let module = |rest| quoted(rest).map(|(value, _)| value);
        Self {
            imports: preludes(text, "@import").filter_map(import).collect(),
            modules: ["@plugin", "@config"]
                .iter()
                .flat_map(|at_rule| preludes(text, at_rule))
                .filter_map(module)
                .collect(),
        }
    }
}

/// The text from the start of each `at_rule`'s prelude on.
fn preludes<'a>(text: &'a str, at_rule: &str) -> impl Iterator<Item = &'a str> {
    text.split(at_rule).skip(1).map(str::trim_start)
}

/// `x` in `url(x)`, `url("x")` and `url('x')`.
fn url(text: &str) -> Option<&str> {
    let function = text.get(..4)?;
    if !function.eq_ignore_ascii_case("url(") {
        return None;
    }
    let argument = text[4..].trim_start();
    match quoted(argument) {
        Some((value, _)) => Some(value),
        None => Some(argument.split_once(')')?.0.trim_end()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ways_of_naming_a_file() {
        let stylesheet = Stylesheet::parse(
            r#"
            @import "a";
            @import 'b.css' layer(base);
            @import url("c");
            @import url( 'd' ) screen;
            @import URL( e/f.css );
            @import url("https://example.com/(x).css");
            @import url(open
            "#,
        );
        assert_eq!(
            stylesheet.imports,
            [
                "a",
                "b.css",
                "c",
                "d",
                "e/f.css",
                "https://example.com/(x).css"
            ]
        );

        let stylesheet =
            Stylesheet::parse("@config '../c.ts'; @plugin \"./p\" { x: 1 } @plugin url(q);");
        assert_eq!(stylesheet.modules, ["./p", "../c.ts"]);
    }
}
