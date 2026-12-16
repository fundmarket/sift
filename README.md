# sift

Finds unused files, exports and dependencies in an npm workspace.

## Installation

Install with cargo:

```sh
cargo install --git https://github.com/fundmarket/sift
```

This installs the `sift` binary into `~/.cargo/bin`. To upgrade, run the same command again with `--force`.

After the first release, prebuilt binaries for Linux (x86_64, musl), macOS (aarch64) and Windows (x86_64) will be attached to each [GitHub release](https://github.com/fundmarket/sift/releases). With mise, pin a version in `mise.toml`:

```toml
[tools]
"github:fundmarket/sift" = "1"
```

The repository is private, so mise needs a `GITHUB_TOKEN` with read access to it.

## Releasing

Run `mise run release` on an up-to-date, clean `main`. It tags `HEAD` as `v(N+1)`, where `vN` is the latest release tag on `origin`, and pushes the tag. The pushed tag triggers a workflow that builds the binaries and publishes them as a GitHub release.

## Usage

Run `sift` in the workspace root (the directory holding the root `package.json`), or pass `--root <dir>`. It exits with 0 when there are no findings, 1 when there are, and 2 on errors.

Entry points no manifest names, such as modules started by a deploy, go in `sift.toml` in the workspace root:

```toml
[package.my-worker]
entries             = ["src/commands/cleanup.ts"]
ignore-dependencies = ["pino-pretty"]
```

Run `sift --help` to see the available options.
