---
name: sift
description: Use the `sift` CLI to find unused files, unused exports, unused or unlisted dependencies and unresolved imports in an npm/TypeScript workspace. Trigger this skill whenever the user wants to find dead code, clean up a JS/TS monorepo, check which dependencies or exports are unused, edit `sift.toml`, or references the `sift` binary by name.
---

# sift

`sift` walks the module graph of an npm workspace from each package's entry points and reports what nothing reaches. If the user is editing sift's own source, follow `AGENTS.md`; this file is about *using* the binary.

## Running it

```bash
sift                      # in the workspace root
sift --root path/to/repo  # elsewhere
sift --config other.toml  # must exist; defaults to <root>/sift.toml, if there is one
```

Install the workspace's dependencies first (`npm install`): sift reads which commands a dependency provides from `node_modules`. Without it, a dependency only run from `scripts` under another name (`tsc` for `typescript`) is reported as unused. When declared dependencies are missing, a `warning:` line on stderr says so; it changes neither the report nor the exit code.

The root `package.json` must have a `workspaces` array of directories and globs: `packages/*`, `packages/**`, `packages/*-service`, and `!packages/legacy` to exclude a match wherever it's listed. As in npm, `*` doesn't cross a `/`, and matches without a `package.json` or in `node_modules` are skipped. A package nested in another owns its own files. Exit codes: `0` no findings, `1` findings, `2` error (message on stderr). Output is plain text, one section per kind, each line `path:line  name` relative to the root:

- **Unused files** — source files no entry point reaches, except hidden ones. They aren't parsed, so they may hold syntax errors; a reachable file that doesn't parse is an error
- **Unused exports** — exports no reachable module imports and their own module doesn't reference
- **Unused dependencies** — `dependencies`/`devDependencies` no reachable module of that package names
- **Unlisted dependencies** — packages imported but not declared in the importing package's manifest (`peerDependencies` and `optionalDependencies` count as declared, and are never reported as unused)
- **Unresolved imports** — relative, workspace or `#name` imports that resolve to no file, including subpaths a workspace package's `exports` doesn't list

A module is reached through `import`/`export … from`, `import()`, `require("x")` and `require.resolve("x")` with a literal argument (unless `require` is a local binding, such as a `createRequire` result), `import x = require("x")`, `import("x").T` in types, `/// <reference types|path="x" />` at the top of a file, and `new URL("./x", import.meta.url)`. All but the first count every export of the target as used. A `new URL` target that doesn't exist is not reported, and a declared `@types/x` satisfies `import("x").T` and `/// <reference types="x" />` without `x`.

## What counts as an entry point

- `main` and `exports` in each `package.json`, mapped from compiled output back to sources via each `tsconfig*.json`'s `outDir`/`rootDir`. Every source file a `*` pattern in `exports` matches is an entry point, unless a `null` target excludes it. When a package has `exports`, only the subpaths it lists can be imported
- Files named in `bin`, mapped to sources the same way
- `src=` paths in `index.html`
- Files directly in `tests/`, `vite.config.*`, `vitest.config.*`, `tailwind.config.*` and `.d.ts` files
- Modules CSS files name by a relative path in Tailwind CSS's `@plugin` or `@config`
- `entries` in `sift.toml`

Files named in `scripts` are not entry points: a module started by `"start": "node src/main.ts"` must be listed in `entries`.

Hidden files, and files in hidden directories such as `.storybook`, are never entry points by convention or through a `*` pattern, and never reported as unused, since the tool that owns them loads them. Nothing they name counts unless they are imported, named explicitly in a manifest or listed in `entries`; from there on they are analyzed like any other module. List `.storybook/main.ts` in `entries`, for example, to count the dependencies it imports. Stylesheets among them are not read.

Dependencies count as used when imported in any of those ways, run from `scripts` (by name or by one of their `bin`s), named in tsconfig `types`/`extends`, or referenced by CSS `@import` (also as `url(…)`), `@plugin` or `@config`.

When `exports` or `imports` gives a subpath several conditions or fallbacks, every file they name is reached and an import of a name counts as using it in each of them, since the condition that applies depends on the tool loading the package. The same goes for `main`, `module` and `browser` when another package imports one without `exports`. A `.d.ts` file named beside a module with code is taken to describe it.

Imports matching `paths` in one of the package's `tsconfig*.json` files (including inherited `paths`) resolve to the aliased file. When no target exists, the import is taken for a package.

Node.js builtins must be imported with the `node:` prefix (`node:fs`). A bare `fs` or `events` is taken for an npm package of that name, so it's reported as an unlisted dependency unless declared; fix it by adding the prefix. Only `node:` imports count as using `@types/node`. Other URL-like imports (`virtual:`, `data:`, `https:`) are ignored.

## Handling findings

Before deleting something sift reports, check whether it's started some way sift can't see (`scripts`, a deploy config, a Dockerfile, a cron job). If it is, add it to `sift.toml` rather than deleting it:

```toml
[package."@scope/name"]   # the package's `name` from package.json
entries             = ["src/main.ts", "src/commands/job.ts"]  # relative to the package
ignore-dependencies = ["pino-pretty"]                         # loaded without an import
```

Unknown keys and package names not in the workspace are errors, as are `entries` that don't exist. Re-run `sift` after each change; removing an unused file can make further files and exports unused.
