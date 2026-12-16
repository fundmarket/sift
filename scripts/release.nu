#!/usr/bin/env nu
# Tags HEAD as v(N+1), where vN is the highest release tag on the remote, and
# pushes the tag, which triggers the release workflow.

const remote = "origin"
const branch = "main"

def fail [msg: string] {
    error make --unspanned { msg: $msg }
}

def main [] {
    if (git rev-parse --abbrev-ref HEAD | str trim) != $branch {
        fail $"releases are tagged from ($branch)"
    }
    if (git status --porcelain | is-not-empty) {
        fail "working tree is not clean"
    }

    git fetch --quiet $remote $branch
    let head = git rev-parse HEAD | str trim
    if $head != (git rev-parse $"($remote)/($branch)" | str trim) {
        fail $"HEAD differs from ($remote)/($branch); push or pull first"
    }

    # The remote is the source of truth: local tags may be stale or unpushed.
    # Annotated tags are listed twice: once for the tag object and once,
    # suffixed `^{}`, for the commit it points at.
    let tags = git ls-remote --tags $remote
        | lines
        | parse --regex '^(?<sha>[0-9a-f]+)\trefs/tags/(?<tag>v(?<n>\d+))(?:\^\{\})?$'

    let released_at_head = $tags | where sha == $head | get tag | uniq
    if ($released_at_head | is-not-empty) {
        fail $"HEAD is already released as ($released_at_head | str join ', ')"
    }

    let latest = $tags | get n | each { into int } | append 0 | math max
    let next = $"v($latest + 1)"

    git tag --annotate $next --message $next
    git push $remote $"refs/tags/($next)"
    print $"Released ($next)"
}
