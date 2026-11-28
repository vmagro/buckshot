load("//rust:rust_library.bzl", "rust_library")

ProtobufLibraryInfo = provider(
    fields = [
        "srcs",  # list[Artifact] — direct .proto sources
        "transitive_srcs",  # tset of struct(srcs: list[Artifact]) — own + deps' sources
    ]
)

ProtobufCodegenInfo = provider(
    fields = [
        "descriptors",  # Artifact — FileDescriptorSet (protoc --include_imports) for the compiled sources
    ]
)

_ProtoSrcs = transitive_set()

def _proto_sources_manifest_impl(ctx):
    # Produce a small manifest as the default output so `buck2 build`
    # against a protobuf_library has something concrete to materialize.
    manifest = ctx.actions.declare_output(ctx.label.name + ".srcs")
    lines = [s.short_path for s in ctx.attrs.srcs]
    ctx.actions.write(manifest, "\n".join(lines) + "\n")
    return manifest

# Shared source closure: a target's own sources plus every transitive
# dep's sources. Both the codegen runner (to resolve imports) and the
# aggregating library (to re-export the closure) build it from the same
# inputs.
def _proto_srcs_tset(ctx, deps):
    return ctx.actions.tset(
        _ProtoSrcs,
        children = [d[ProtobufLibraryInfo].transitive_srcs for d in deps],
        value = struct(srcs = ctx.attrs.srcs),
    )

# First-pass codegen runner: compile `srcs` with the codegen binary into a
# single self-contained lib.rs (so the consuming rust_library only needs one
# source artifact, no directory-as-source dance) plus the protoc
# FileDescriptorSet the lib was compiled from. Instantiated hidden
# (`visibility = []`) by the macro as `:<name>__<lang>_codegen`; the
# top-level `:<name>` target depends on it and re-exports both outputs as
# `:<name>[<lang>-codegen]` sub-targets.
def _protobuf_codegen_impl(ctx):
    lib_rs = ctx.actions.declare_output("lib.rs")
    descriptors = ctx.actions.declare_output("descriptors.bin")
    info = ProtobufLibraryInfo(
        srcs = ctx.attrs.srcs,
        transitive_srcs = _proto_srcs_tset(ctx, ctx.attrs.deps),
    )

    cmd = cmd_args(
        ctx.attrs._codegen[RunInfo],
        cmd_args(ctx.attrs._protoc[DefaultInfo].default_outputs[0], format = "--protoc={}"),
    )
    cmd.add(cmd_args(lib_rs.as_output(), format = "--out={}"))
    cmd.add(cmd_args(descriptors.as_output(), format = "--descriptors={}"))

    for proto_path, rust_path in ctx.attrs.extern_paths.items():
        cmd.add(cmd_args("--extern-path={}={}".format(proto_path, rust_path)))
    if ctx.attrs.client:
        cmd.add(cmd_args("--client"))

    # Direct sources are compiled; the whole transitive source closure rides
    # along as import-resolution candidates so the codegen can infer
    # protoc's `--proto-path` roots from the sources' `import` statements
    # instead of spelling a repo-relative directory (which breaks whenever
    # this cell is nested or renamed). Everything on the command line is an
    # artifact, so Buck paths it correctly in any cell layout.
    for s in info.srcs:
        cmd.add(s)
    for batch in info.transitive_srcs.traverse():
        for s in batch.srcs:
            cmd.add(cmd_args(s, format = "--available-src={}"))

    ctx.actions.run(
        cmd,
        category = ctx.attrs.category,
        identifier = ctx.label.name,
    )
    return [
        DefaultInfo(default_output = lib_rs),
        ProtobufCodegenInfo(descriptors = descriptors),
    ]

_protobuf_codegen = rule(
    attrs = {
        "category": attrs.string(),
        "client": attrs.bool(default = False),
        "deps": attrs.list(attrs.dep(providers = [ProtobufLibraryInfo]), default = []),
        "extern_paths": attrs.dict(attrs.string(), attrs.string(), default = {}),
        "srcs": attrs.list(attrs.source()),
        "_codegen": attrs.exec_dep(),
        "_protoc": attrs.exec_dep(default = "buckshot//protobuf/protoc:protoc"),
    },
    impl = _protobuf_codegen_impl,
)

def _protobuf_library_impl(ctx):
    manifest = _proto_sources_manifest_impl(ctx)

    info = ProtobufLibraryInfo(
        srcs = ctx.attrs.srcs,
        transitive_srcs = _proto_srcs_tset(ctx, ctx.attrs.deps),
    )

    # Re-export the hidden codegen runners' outputs as sub-targets: the
    # lib.rs for the `-rust`/`-tonic` siblings' `mapped_srcs`, and the
    # FileDescriptorSet for downstream schema registries.
    sub_targets = {}
    if ctx.attrs.rust_codegen != None:
        codegen = ctx.attrs.rust_codegen
        sub_targets["rust-codegen"] = [
            codegen[DefaultInfo],
            codegen[ProtobufCodegenInfo],
        ]
    if ctx.attrs.tonic_codegen != None:
        codegen = ctx.attrs.tonic_codegen
        sub_targets["tonic-codegen"] = [
            codegen[DefaultInfo],
            codegen[ProtobufCodegenInfo],
        ]

    return [
        DefaultInfo(default_output = manifest, other_outputs = ctx.attrs.srcs, sub_targets = sub_targets),
        info,
    ]

_protobuf_library = rule(
    attrs = {
        "deps": attrs.list(attrs.dep(providers = [ProtobufLibraryInfo]), default = []),
        "rust_codegen": attrs.option(attrs.dep(providers = [DefaultInfo, ProtobufCodegenInfo]), default = None),
        "srcs": attrs.list(attrs.source()),
        "tonic_codegen": attrs.option(attrs.dep(providers = [DefaultInfo, ProtobufCodegenInfo]), default = None),
    },
    impl = _protobuf_library_impl,
)

def protobuf_library(
    name,
    srcs,
    deps = [],
    include_deps = [],
    languages = ["rust"],
    rust_deps = [],
    runtime_deps = None,
    tonic_runtime_deps = None,
    extern_paths = {},
    tonic_client = False,
    visibility = ["PUBLIC"],
):
    """Declare a protobuf_library + sibling language library target(s).

    The default-named target (`:<name>`) is the native protobuf_library —
    other `protobuf_library`s can list it in `deps`. `:<name>-rust` is the
    generated rust_library (prost messages); that is what Rust callers
    depend on.

    `runtime_deps` is the prost runtime for `-rust`. It defaults to
    buckshot's own `prost` + `prost-types`, but a downstream repo with
    its own vendored tree MUST override it: prost types only unify when
    every crate in the link shares one `prost` instance, and a
    cross-cell `prost` is a second instance even at the same version.
    `rust_deps` carries any further caller-specific deps.

    `"tonic"` in `languages` additionally emits `:<name>-tonic`: a
    self-contained rust_library with the prost messages *and* the tonic
    gRPC server (server only, no client). `tonic_runtime_deps` is its
    runtime (`prost` + `prost-types` + `tonic` + `tonic-prost`); the same
    downstream-override rule applies. A `-tonic` lib's proto `deps`
    resolve to their `-tonic` siblings, so the whole dep closure must
    enable `tonic`. `-rust` and `-tonic` share a crate name, so one Rust
    target cannot depend on both.

    `extern_paths` maps proto package prefixes to Rust crates
    (`{".google.rpc": "::rpc_status"}`) for message types that live in a
    *different* generated crate (i.e. one of `deps`): each key is passed
    to prost as an `extern_path`, so references are emitted as absolute
    paths into that crate. Well-known `google.protobuf.*` types need no
    entry; they map to `prost-types` automatically. Every `deps` entry
    whose types appear in this library's messages or services needs a
    mapping here (it is harmless to map a dep whose types never appear).

    `tonic_client` additionally generates the tonic gRPC *client* in the
    `-tonic` lib (off by default). Clients exist for round-trip tests;
    servers never need them.

    Import roots are inferred, not configured: the codegen parses each
    source's `import "..."` statements and resolves them against the union
    of `srcs` and every transitive dep's `srcs`, so there is no import root
    to keep in sync with the repo layout (a hardcoded repo-relative root
    breaks whenever this cell is nested or renamed). Every imported file
    must therefore be covered by `deps` or `include_deps`; an uncovered
    import fails the codegen naming the missing path and the fix.

    `languages` may be `[]`: then `:<name>` is import-only (its `srcs`
    are still visible to dependents' codegen, e.g. for well-known types
    that prost maps to `prost-types` instead of compiling) and no Rust
    library is emitted. List import-only layers in `include_deps` rather
    than `deps`: both contribute their `srcs` to this library's codegen,
    but only `deps` become `-rust`/`-tonic` sibling edges on the emitted
    Rust libraries (an import-only layer has no sibling to edge to).

    The codegen itself runs in hidden first-pass targets
    (`:<name>__rust_codegen`, `:<name>__tonic_codegen`, `visibility = []`):
    each compiles `srcs` into a single `lib.rs` plus the protoc
    `FileDescriptorSet` (with `--include_imports`) it compiled from. The
    top-level `:<name>` target depends on them and re-exports both outputs
    as sub-targets — `:<name>[rust-codegen]`, `:<name>[tonic-codegen]` —
    carrying the `lib.rs` (`DefaultInfo`) and the descriptor set
    (`ProtobufCodegenInfo.descriptors`), so downstream macros can build
    schema registries without re-running protoc. The `-rust`/`-tonic`
    siblings below consume the `lib.rs` via `mapped_srcs`.
    """
    _protobuf_library(
        name = name,
        deps = deps + include_deps,
        rust_codegen = ":" + name + "__rust_codegen" if "rust" in languages else None,
        srcs = srcs,
        tonic_codegen = ":" + name + "__tonic_codegen" if "tonic" in languages else None,
        visibility = visibility,
    )

    if "rust" in languages:
        _protobuf_codegen(
            name = name + "__rust_codegen",
            _codegen = "buckshot//protobuf:proto_codegen",
            category = "proto_rust_codegen",
            client = False,
            deps = deps + include_deps,
            extern_paths = extern_paths,
            srcs = srcs,
            visibility = [],
        )

    if "tonic" in languages:
        _protobuf_codegen(
            name = name + "__tonic_codegen",
            _codegen = "buckshot//protobuf:tonic_codegen",
            category = "proto_tonic_codegen",
            client = tonic_client,
            deps = deps + include_deps,
            extern_paths = extern_paths,
            srcs = srcs,
            visibility = [],
        )

    if "rust" in languages:
        if runtime_deps == None:
            runtime_deps = [
                "@buckshot//third-party/rust:prost",
                "@buckshot//third-party/rust:prost-types",
            ]
        rust_library(
            name = name + "-rust",
            crate = name.replace("-", "_"),
            crate_root = "lib.rs",
            deps = [d + "-rust" for d in deps] + rust_deps + runtime_deps,
            edition = "2024",
            mapped_srcs = {":" + name + "[rust-codegen]": "lib.rs"},
            srcs = [],
            unittests = False,
            visibility = visibility,
        )

    if "tonic" in languages:
        if tonic_runtime_deps == None:
            tonic_runtime_deps = [
                "@buckshot//third-party/rust:prost",
                "@buckshot//third-party/rust:prost-types",
                "@buckshot//third-party/rust:tonic",
                "@buckshot//third-party/rust:tonic-prost",
            ]
        rust_library(
            name = name + "-tonic",
            crate = name.replace("-", "_"),
            crate_root = "lib.rs",
            deps = [d + "-tonic" for d in deps] + rust_deps + tonic_runtime_deps,
            edition = "2024",
            mapped_srcs = {":" + name + "[tonic-codegen]": "lib.rs"},
            srcs = [],
            unittests = False,
            visibility = visibility,
        )
