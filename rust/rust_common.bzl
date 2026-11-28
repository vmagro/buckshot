"""Shared helpers for the `rust_library`/`rust_binary` shims."""

load(":rust_check.bzl", "is_rust_src")


def unittest_kwargs(kwargs, *, test_deps, test_env, test_link_style):
    """Derive `rust_test` kwargs from a sibling library/binary's kwargs.

    `kwargs` is the shim's own `**kwargs` (everything the caller passed
    through to the native rule). `proc_macro` is library/binary-only and
    is dropped; `test_deps` extend `deps`, `test_env` merges over `env`,
    and `test_link_style` becomes the test's `link_style` (needed when
    tests call into prebuilt shared native libs, which the default static
    link style cannot link).
    """
    test_kwargs = dict(kwargs)
    # Not a `rust_test` attr; proc-macro crates skip unittests anyway.
    test_kwargs.pop("proc_macro", None)
    if test_deps:
        # Plain `+`, not `list()`: `deps` may be a `select()`, which must
        # stay deferred (`select() + [...]` is a concat, `list()` on it
        # is an analysis-time error).
        test_kwargs["deps"] = test_kwargs.get("deps", []) + test_deps
    env = test_kwargs.get("env", {})
    if test_env:
        if type(env) != "dict":
            fail("test_env requires a plain-dict `env`, got: {}".format(type(env)))
        merged = dict(env)
        merged.update(test_env)
        env = merged
    test_kwargs["env"] = env
    if test_link_style != None:
        test_kwargs["link_style"] = test_link_style
    return test_kwargs


def check_target_kwargs(name, kwargs, *, clippy, rustfmt_toolchain):
    """Derive `rust_check` kwargs from a sibling library/binary's kwargs."""
    check_kwargs = {
        # `check_srcs`, not `srcs`: see the attr comment on `rust_check`.
        "check_srcs": [s for s in kwargs.get("srcs", []) if is_rust_src(s)],
        "edition": kwargs.get("edition", "2024"),
        "library": ":" + name,
        "clippy": clippy,
    }
    for attr in ("visibility", "default_target_platform", "target_compatible_with"):
        if attr in kwargs:
            check_kwargs[attr] = kwargs[attr]
    if rustfmt_toolchain != None:
        check_kwargs["rustfmt_toolchain"] = rustfmt_toolchain
    return check_kwargs
