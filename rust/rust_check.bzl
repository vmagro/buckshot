"""Per-target rustfmt + clippy gate.

`rust_check` behaves as a buck `test`:

  * `buck2 test :<name>-check` — verifies rustfmt and clippy. rustfmt is
    invoked with `--check`; clippy is exercised by depending on the
    library's `[clippy.txt]` subtarget so the prelude's clippy action
    is forced to build, and any errors surface as test failures.
  * `buck2 run :<name>-check[fmt]` — runs rustfmt on the source files
    in-place to fix formatting.

Clippy fixes go through `buckshot rust clippy --fix`, which applies the
prelude's machine-applicable suggestions and re-checks.

The `rust_library`/`rust_binary` shims emit one of these per target
(`:<name>-check`); instantiate the rule directly only for crates the
shims don't cover.

rustfmt comes from a nightly toolchain (both rustfmt.tomls in the wild
use nightly-only options); clippy comes from the sibling
library/binary's `[clippy.txt]` subtarget. Neither uses whatever
happens to be on `$PATH`.

Beyond gating, the rule publishes the tools' structured outputs
through `CheckViolationsInfo` (see `//scripts/check_violations.bzl`):
the sibling's `[clippy.json]` artifact plus a `rustfmt --emit json`
artifact produced by its own action below. The
`collect_check_violations` BXL materializes those for any mix of
targets, and `buckshot ci report-checks` normalizes them into GitHub
`file,line` annotations plus inline PR review comments — the same
information as the test failure, but on the exact lines. Test logs are
never parsed: the structured outputs are the source of truth.
"""

load("@prelude//rust:rust_toolchain.bzl", "RustToolchainInfo")
load("//scripts/check_violations.bzl", "CheckViolationsInfo")

# The prelude's `[clippy]` rustc action is "infallible": it always exits
# zero, with any clippy errors written into the `clippy.txt` artifact
# (see `prelude/rust/tools/rustc_action.py`). Depending on the artifact
# is therefore not enough — we must inspect it and fail when non-empty.
# With `deny_on_check_lints = ["warnings"]` on the toolchain, that file
# is empty iff clippy has nothing to say.
_CHECK_SH = """\
#!/usr/bin/env bash
set -euo pipefail
RUSTFMT="$1"; shift
EDITION="$1"; shift
CLIPPY_TXT="$1"; shift
"$RUSTFMT" --check --config skip_children=true --edition "$EDITION" "$@"
if [ -n "$CLIPPY_TXT" ] && [ -s "$CLIPPY_TXT" ]; then
    echo "clippy reported issues:" >&2
    cat "$CLIPPY_TXT" >&2
    exit 1
fi
"""

# Runs the hermetic rustfmt over the check sources in `--emit json`
# mode and captures the JSON report. `--emit json` never rewrites the
# inputs (like `--check`, but machine-readable: one entry per file
# with line ranges plus the expected replacement text), and exits zero
# here — but some rustfmt versions exit nonzero on diffs, so the shim
# swallows the status and always produces the artifact. The *test*
# above is what gates; this artifact is for analysis (BXL + reporter)
# and must exist whether or not the sources are clean.
#
# `skip_children` keeps rustfmt from descending into `mod` files: every
# source is passed explicitly, so descent would only re-process files
# reachable several ways and emit one report entry per visit (tripling
# violations for shared modules). The check and fix invocations below
# pass the same flag for a consistent file set.
_RUSTFMT_JSON_SH = """\
#!/usr/bin/env bash
set -u
RUSTFMT="$1"; shift
OUT="$1"; shift
EDITION="$1"; shift
"$RUSTFMT" --config skip_children=true --edition "$EDITION" --emit json "$@" > "$OUT" || true
"""

def is_rust_src(src):
    """Filter for `.rs` entries in a `srcs` list.

    `srcs` lists may include non-rust files (e.g. include_str! data,
    `.proto` companions). rustfmt only knows about `.rs`. `src` may be a
    string label (`"src/lib.rs"`, `":generated"`) or a buck artifact ref —
    only string-typed entries are inspected.
    """
    if type(src) != "string":
        return True
    return src.endswith(".rs")

def _rust_check_impl(ctx):
    rustfmt_toolchain = ctx.attrs.rustfmt_toolchain[RustToolchainInfo]
    rustfmt = cmd_args(rustfmt_toolchain.sysroot_path, format = "{}/bin/rustfmt")

    # Locate the sibling library/binary's `[clippy.txt]` subtarget. The
    # artifact is empty iff clippy is clean — used by the test command —
    # and its `[clippy.json]` sibling carries the same diagnostics
    # structured (one JSON object per line), published below for
    # analysis. Skipped when `clippy = False` (e.g. wasm targets, where
    # the prelude clippy wrapper currently errors on config-file lookup).
    clippy_txt = None
    clippy_json = None
    if ctx.attrs.clippy and ctx.attrs.library != None:
        sub_targets = ctx.attrs.library[DefaultInfo].sub_targets
        txt_sub = sub_targets.get("clippy.txt")
        if txt_sub != None:
            outs = txt_sub[DefaultInfo].default_outputs
            if outs:
                clippy_txt = outs[0]
        json_sub = sub_targets.get("clippy.json")
        if json_sub != None:
            outs = json_sub[DefaultInfo].default_outputs
            if outs:
                clippy_json = outs[0]

    shim = ctx.actions.write(
        "rust_check.sh",
        _CHECK_SH,
        is_executable = True,
    )

    rustfmt_check_cmd = cmd_args(shim, rustfmt, ctx.attrs.edition)
    rustfmt_check_cmd.add(clippy_txt if clippy_txt != None else "")
    for src in ctx.attrs.check_srcs:
        rustfmt_check_cmd.add(src)

    rustfmt_fix_cmd = cmd_args(rustfmt, "--config", "skip_children=true", "--edition", ctx.attrs.edition)
    for src in ctx.attrs.check_srcs:
        rustfmt_fix_cmd.add(src)

    # The hermetic rustfmt's `--emit json` report over the same sources,
    # for analysis (never gating — the test above gates). With no
    # sources there is nothing to format, so publish an empty report
    # without running the tool (which would otherwise block on stdin).
    rustfmt_json = ctx.actions.declare_output("rustfmt.json")
    if ctx.attrs.check_srcs:
        json_shim = ctx.actions.write(
            "rustfmt_json.sh",
            _RUSTFMT_JSON_SH,
            is_executable = True,
        )
        json_cmd = cmd_args(json_shim, rustfmt, rustfmt_json.as_output(), ctx.attrs.edition)
        for src in ctx.attrs.check_srcs:
            json_cmd.add(src)
        ctx.actions.run(json_cmd, category = "rustfmt_json", identifier = "rustfmt_json")
    else:
        ctx.actions.write(rustfmt_json.as_output(), "[]\n")

    reports = [
        struct(
            format = "rustfmt-json",
            output = rustfmt_json,
            tool = "rustfmt",
        )
    ]
    if clippy_json != None:
        reports.append(
            struct(
                format = "clippy-json",
                output = clippy_json,
                tool = "clippy",
            )
        )

    sub_targets = {
        "fmt": [
            DefaultInfo(),
            RunInfo(args = rustfmt_fix_cmd),
        ],
        "rustfmt.json": [DefaultInfo(default_output = rustfmt_json)],
    }
    if clippy_json != None:
        sub_targets["clippy.json"] = [DefaultInfo(default_output = clippy_json)]

    return [
        DefaultInfo(
            default_output = rustfmt_json,
            sub_targets = sub_targets,
        ),
        ExternalRunnerTestInfo(
            command = [rustfmt_check_cmd],
            run_from_project_root = True,
            type = "rust_check",
            use_project_relative_paths = True,
        ),
        CheckViolationsInfo(reports = reports),
    ]

rust_check = rule(
    attrs = {
        # Named `check_srcs` (not `srcs`) on purpose: rust-project's
        # `resolve_deps.bxl` unconfigured-deps fallback keys off the `srcs`
        # attr name plus a `lib.rs`/`main.rs` crate-root guess, and emits a
        # `"kind": null` entry for any non-Rust rule that matches. The
        # pinned `rust-project` binary deserializes `kind` into a
        # non-optional enum, so such a target breaks
        # `rust-project develop //...` with
        # `JSON parse error ... kind: expected value`.
        "check_srcs": attrs.list(attrs.source()),
        "clippy": attrs.bool(default = True),
        "edition": attrs.string(default = "2024"),
        # Sibling rust_library/rust_binary. Reaches into its DefaultInfo
        # `[clippy.txt]` subtarget to hook clippy into the test.
        "library": attrs.option(attrs.dep(), default = None),
        # Formatting toolchain: nightly rustfmt for the nightly-only
        # rustfmt.toml options. Public (not `_`-private) so consuming
        # repos can pin their own (e.g. a dated nightly, so formatting
        # output never shifts under a toolchain bump).
        "rustfmt_toolchain": attrs.toolchain_dep(
            default = "@buckshot//rust/toolchains:nightly",
            providers = [RustToolchainInfo],
        ),
    },
    impl = _rust_check_impl,
)
