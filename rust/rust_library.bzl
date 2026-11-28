load(":rust_check.bzl", "rust_check")
load(":rust_common.bzl", "check_target_kwargs", "unittest_kwargs")
load(":rust_test.bzl", "rust_test")

def rust_library(
    *,
    name: str,
    unittests: bool = True,
    check: bool = True,
    check_clippy: bool = True,
    test_deps = [],
    test_env = {},
    test_link_style = None,
    rustfmt_toolchain = None,
    **kwargs,
):
    """`rust_library` plus a `<name>-unittest` and a `<name>-check` sibling.

    The unittest compiles the same sources with `--test` (skipped for
    `proc_macro` crates). `test_deps` extend the test's `deps`, `test_env`
    merges over the test's `env`, and `test_link_style` becomes the test's
    `link_style`. The check sibling is a `rust_check` (rustfmt + clippy as
    `buck test`); `check_clippy = False` skips the clippy half (e.g. wasm
    targets, whose fixes go through `buckshot rust clippy --fix`).
    `rustfmt_toolchain` overrides the check's default nightly rustfmt.
    """
    native.rust_library(name = name, **kwargs)
    if unittests and not kwargs.get("proc_macro", False):
        rust_test(
            name = name + "-unittest",
            **unittest_kwargs(
                kwargs,
                test_deps = test_deps,
                test_env = test_env,
                test_link_style = test_link_style,
            ),
        )
    if check:
        rust_check(
            name = name + "-check",
            **check_target_kwargs(
                name,
                kwargs,
                clippy = check_clippy,
                rustfmt_toolchain = rustfmt_toolchain,
            ),
        )
