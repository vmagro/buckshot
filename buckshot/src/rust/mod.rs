//! Generates a buck2 rust toolchain `BUCK` file from a rustup release-channel
//! TOML.
//!
//! Reads the channel TOML at the given URL (e.g.
//! `https://static.rust-lang.org/dist/2026-04-27/channel-rust-nightly.toml`),
//! picks rustc / rust-std / clippy / rustfmt / cargo packages for every
//! requested host triple, plus rust-std for any cross-compile target and
//! one platform-independent rust-src archive, HEADs each archive URL for
//! its size (the TOML carries no sizes), and writes a BUCK file whose
//! `downloaded_rust_toolchain` call uses
//!
//!   - `select()` keyed on host os/cpu constraints for host-side components
//!     (rustc, clippy, rustfmt, cargo, rust_std_host) -- these resolve in
//!     the consumer's *execution* platform via `attrs.exec_dep`, so the
//!     same toolchain target works on any supported build host.
//!
//!   - `select()` keyed on target os/cpu constraints for the target rust-std
//!     + the `--target=` triple -- these resolve in the consumer's *target*
//!       platform, so a wasm32 consumer pulls in the wasm rust-std without
//!       affecting which rustc binary runs.
//!
//! After writing the instance it refreshes `rust/toolchains/BUCK` (the
//! rolling `nightly`/`stable` aliases) from the releases on disk, so the
//! whole tree stays consistent in one run.
//!
//! Re-run any time the upstream channel changes; the generated files are
//! deterministic for a given input.

mod clippy;
mod manifest;
mod rust_project;
mod starlark;

use std::path::PathBuf;

use anyhow::Context;
use clap::Args;
pub use clippy::ClippyArgs;
pub use clippy::clippy;
pub use rust_project::RustProjectArgs;
pub use rust_project::rust_project;

fn default_hosts() -> Vec<String> {
    [
        "aarch64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        "aarch64-pc-windows-msvc",
        "x86_64-pc-windows-msvc",
    ]
    .map(str::to_string)
    .to_vec()
}

fn default_targets() -> Vec<String> {
    [
        "wasm32-unknown-unknown",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        "aarch64-apple-darwin",
        // Windows targets use the GNU ABI, not MSVC: the cxx toolchain links
        // through `zig c++`, which speaks the GNU driver (`-shared`, `.o`
        // objects) and rejects rustc's MSVC-style flags (`/NOLOGO`, `/OUT:`,
        // ...) for `-msvc` targets. Same choice as `cargo-zigbuild`.
        // (The windows *hosts* above stay `-msvc`: rustup only ships
        // msvc-hosted rustc/cargo binaries, and host tools just need to run.)
        // ARM64 Windows has no classic `-gnu` target: rustup ships
        // `aarch64-pc-windows-gnullvm` (LLVM-based GNU ABI, `target_env`
        // still `gnu`) instead, linked through the same
        // `zig c++ -target aarch64-windows-gnu`.
        "aarch64-pc-windows-gnullvm",
        "x86_64-pc-windows-gnu",
    ]
    .map(str::to_string)
    .to_vec()
}

#[derive(Args)]
pub struct ToolchainArgs {
    /// URL to a rustup channel TOML.
    #[arg(long)]
    channel_toml: String,

    /// Host triple to support (repeatable). Each gets its own
    /// rustc/rust-std/clippy/rustfmt/cargo archives.
    #[arg(long = "host", default_values_t = default_hosts())]
    hosts: Vec<String>,

    /// Cross-compile target triple (repeatable). Adds a rust-std archive for
    /// each. Hosts double as their own target -- no need to list them here.
    #[arg(long = "target", default_values_t = default_targets())]
    targets: Vec<String>,

    #[arg(long, default_value = "2024")]
    default_edition: String,

    #[arg(long)]
    no_cargo: bool,

    #[arg(long)]
    no_rustfmt: bool,

    /// Path to the BUCK file to write. Defaults to the versioned location
    /// derived from the channel: `rust/toolchains/nightly/<date>/BUCK` for
    /// dated nightlies, `rust/toolchains/stable/<version>/BUCK` for stables.
    #[arg(long)]
    output: Option<PathBuf>,
}

pub async fn generate(args: ToolchainArgs) -> anyhow::Result<()> {
    let body = reqwest::get(&args.channel_toml)
        .await
        .and_then(reqwest::Response::error_for_status)
        .context("fetching channel TOML")?
        .text()
        .await
        .context("fetching channel TOML")?;
    let manifest: manifest::Manifest = toml::from_str(&body).context("parsing channel TOML")?;

    let (channel, version) = manifest::channel_and_version(&manifest, &args.channel_toml)?;
    let output = args
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("rust/toolchains/{channel}/{version}/BUCK")));
    if output.ends_with("rust/toolchain/BUCK") {
        anyhow::bail!(
            "refusing to write a generated instance over rust/toolchain/BUCK: that file holds the hand-written rule wiring shared by every release -- omit --output to write rust/toolchains/{channel}/{version}/BUCK instead"
        );
    }

    let rendered = starlark::render(starlark::RenderInput {
        channel_url: &args.channel_toml,
        manifest: &manifest,
        host_triples: &args.hosts,
        extra_targets: &args.targets,
        default_edition: &args.default_edition,
        include_cargo: !args.no_cargo,
        include_rustfmt: !args.no_rustfmt,
    })
    .await?;

    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(&output, rendered).with_context(|| format!("writing {}", output.display()))?;

    eprintln!("rust toolchain: wrote {}", output.display());

    starlark::refresh_aliases(std::path::Path::new("rust/toolchains"))?;

    Ok(())
}
