load(":rust_check.bzl", "rust_check")
load(":rust_common.bzl", "check_target_kwargs", "unittest_kwargs")

def rust_binary(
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
    """`rust_binary` plus a `<name>-unittest` and a `<name>-check` sibling.

    See `rust_library.bzl` for the sibling semantics (`test_deps`,
    `test_env`, `test_link_style`, `check_clippy`, `rustfmt_toolchain`).
    """
    native.rust_binary(name = name, **kwargs)
    if unittests:
        native.rust_test(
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
