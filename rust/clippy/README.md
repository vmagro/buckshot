# buckshot rust clippy

Local runs go through the CLI, CI through the action below — both wrap
the same [`rust_clippy.bxl`](./rust_clippy.bxl) query.

> The generic post-test reporter (`buckshot ci report-checks`, wired
> into `actions/buck-test`) covers clippy *and* rustfmt for every
> `*-check` target through the shared `CheckViolationsInfo` provider
> (see `scripts/check_violations.bzl`) — that is the path CI annotations
> and PR review comments come from. This page documents the older
> rust-only deep path: same diagnostics, scoped to one language, without
> needing a `*-check` target.

```sh
# check some targets, errors print inline and fail the command
buckshot rust clippy tests//rust/... buckshot//buckshot:buckshot
# check whatever a change touched
buckshot rust clippy $(buckshot ci changed-targets)
# apply machine-applicable suggestions, then re-check leftovers
buckshot rust clippy --fix tests//rust/...
```

`--fix` only applies suggestions marked `MachineApplicable`, skips
suggestions inside macro expansions and overlapping ones, then rebuilds
and reports whatever remains. `--buck2` and `--bxl` override the
executable and query (mirroring the action inputs) when the buckshot
cell lives under another name.

## Action

Runs clippy on the rust targets in a list by shelling out to the CLI
above (`rust clippy --output github`): the BXL reads each rust
target's `RustcExtraOutputsInfo` provider (`clippy.compile_output.diag_json`
— the same artifact the `[clippy.json]` subtarget exposes) and
materializes it; the CLI then fails when any diagnostic is
error-level. Materializing builds the clippy compiles, so there is no
separate `buck2 build` — one BXL invocation does it all. The compile
alone cannot gate: the prelude runs it infallible (`--failure-filter`)
by design, recording diagnostics instead of failing. A toolchain
`-D warnings` (like buckshot's own `deny_on_check_lints`) promotes
warnings to errors here too. Non-rust entries carry no such provider
and are skipped, so a mixed change-affected set feeds in directly:

```yaml
- uses: vmagro/buckshot/rust/clippy@vX.Y.Z
  with:
    targets: ${{ steps.changed.outputs.targets }}
```

Inputs: `targets` (labels or patterns, one per line — a YAML block
scalar is the list idiom; empty skips the check and passes), `buck2`,
`bxl` (provider-reading BXL function; override when the buckshot cell
has another name), `buckshot-target` (CLI target; override when the
cell has another name, or point at `buckshot//buckshot:buckshot` to
build from source), `inline-comments` (default `'true'`). Targets
incompatible with the default platform are skipped, like
`buck2 build --skip-incompatible-targets`.

Outputs: `targets` (rust target labels that were checked), `count`,
`checked` (`'false'` when no rust targets were given).

> The default `buckshot-target` is the vendored prebuilt dotslash
> binary: it must be a release containing `rust clippy` (newer than
> `v0.1.3`) — refresh with `buckshot update <tag>` after cutting one.
> This repo's own workflow builds from source instead, so it covers
> the unreleased subcommand.

Failures land on the exact lines two ways. Every error diagnostic
becomes a `file,line` check annotation, which GitHub renders inline
in PR diffs and on push commit pages alike — no API access needed, so
this covers pushes too. When a PR context is available (a
`pull_request` event, or a push with exactly one associated open PR),
each diagnostic also becomes an inline review comment on the PR head
commit, skipped when an identical comment already exists. Commenting
is best-effort — it needs the `gh` CLI and `pull-requests: write`,
and warns instead of failing when either is missing (forks with
read-only tokens, lines outside the diff) — and `inline-comments:
'false'` turns it off.

Change-gated clippy, replacing an unscoped `uquery kind(...)` over the
whole repo:

```yaml
- id: changed
  uses: vmagro/buckshot/actions/changed-targets@vX.Y.Z
  with:
    # Narrow the universe to first-party cells when some cell cannot
    # be configured (e.g. one with no platform binding).
    extra-args: --universe root//...
- uses: vmagro/buckshot/rust/clippy@vX.Y.Z
  with:
    targets: ${{ steps.changed.outputs.targets }}
```

Scope the universe to first-party cells: vendored third-party crates
are rust targets too, and clippying them is slow and out of your
control.

## Layout

Everything clippy needs lives here:

- [`action.yml`](./action.yml) — the composite action: a thin wrapper
  that runs the CLI below with `--output github` and forwards the
  inputs.
- [`rust_clippy.bxl`](./rust_clippy.bxl) — the BXL function (default
  `bxl:` input): keeps the rust targets in a mixed list and prints one
  `<label> <diagnostics path>` line per checked target.
- [`clippy.rs`](../../buckshot/src/rust/clippy.rs) — the
  `buckshot rust clippy` CLI subcommand (in the main binary, not here):
  runs the BXL, scans the JSON, annotates, comments, and optionally
  `--fix`es. Local runs use it directly; the action shells out to it.
