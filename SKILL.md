---
name: lopper
description: Use the `lopper` CLI to find unused files, unused exports, unused or unlisted dependencies and unresolved imports in an npm/TypeScript workspace. Trigger this skill whenever the user wants to find dead code, clean up a JS/TS monorepo, check which dependencies or exports are unused, edit `lopper.toml`, or references the `lopper` binary by name.
---

# lopper

`lopper` walks the module graph of an npm workspace from each package's entry points and reports what nothing reaches. If the user is editing lopper's own source, follow `AGENTS.md`; this file is about *using* the binary.

## Running it

```bash
lopper                      # in the workspace root
lopper --root path/to/repo  # elsewhere
lopper --config other.toml  # defaults to <root>/lopper.toml
```

The root `package.json` must have a `workspaces` array (`packages/*` style globs or plain paths). Exit codes: `0` no findings, `1` findings, `2` error (message on stderr). Output is plain text, one section per kind, each line `path:line  name` relative to the root:

- **Unused files** — source files no entry point reaches
- **Unused exports** — exports no reachable module imports and their own module doesn't reference
- **Unused dependencies** — `dependencies`/`devDependencies` no reachable module of that package names
- **Unlisted dependencies** — packages imported but not declared in the importing package's manifest
- **Unresolved imports** — relative or workspace imports that resolve to no file

## What counts as an entry point

- `main` and `exports` in each `package.json`, mapped from compiled output back to sources via each `tsconfig*.json`'s `outDir`/`rootDir`
- Files named in `scripts`, and `src=` paths in `index.html`
- Files directly in `tests/`, `vite.config.*`, `vitest.config.*`, `tailwind.config.*` and `.d.ts` files
- `entries` in `lopper.toml`

Dependencies count as used when imported, run from `scripts` (by name or by one of their `bin`s), named in tsconfig `types`/`extends`, or referenced by CSS `@import`/`@plugin`.

## Handling findings

Before deleting something lopper reports, check whether it's started some way lopper can't see (a deploy config, a Dockerfile, a cron job). If it is, add it to `lopper.toml` rather than deleting it:

```toml
[package."@scope/name"]   # the package's `name` from package.json
entries             = ["src/commands/job.ts"]  # relative to the package
ignore-dependencies = ["pino-pretty"]          # loaded without an import
```

Unknown keys and package names not in the workspace are errors, as are `entries` that don't exist. Re-run `lopper` after each change; removing an unused file can make further files and exports unused.
