//! buckshot's own maintenance CLI -- generators for the `BUCK` files this
//! repo needs before it can build itself (npm third-party vendoring, the
//! rust toolchain), grouped under one binary so they share a common
//! dependency set instead of each being its own crate.

mod buck;
mod ci;
mod cxx_toolchain;
mod dotslash;
mod node;
mod python;
mod reapid;
mod releases;
mod rust;
mod update;

use clap::Parser;
use clap::Subcommand;

#[derive(Parser)]
#[command(
    name = "buckshot",
    about = "Generators for buckshot's own third-party/toolchain BUCK files"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Update buckshot's own CLI dotslash manifest to a release tag
    Update(update::UpdateArgs),
    /// buck2 itself (dotslash manifests vendored from releases)
    Buck {
        #[command(subcommand)]
        command: BuckCommand,
    },
    /// CI helpers (affected-target detection for change-gated test runs)
    Ci {
        #[command(subcommand)]
        command: CiCommand,
    },
    /// general rust usage
    Rust {
        #[command(subcommand)]
        command: RustCommand,
    },
    /// cxx toolchain generation
    Cxx {
        #[command(subcommand)]
        command: CxxCommand,
    },
    /// Python generation
    Python {
        #[command(subcommand)]
        command: PythonCommand,
    },
    /// Run the reapid REAPI server
    Reapid(reapid::ReapidArgs),
    /// node management
    Node {
        #[command(subcommand)]
        command: node::NodeCommand,
    },
}

#[derive(Subcommand)]
enum BuckCommand {
    /// Update vendored buck2/tools dotslash manifests to a release tag
    Update(buck::UpdateArgs),
}

#[derive(Subcommand)]
enum CiCommand {
    /// List buck targets affected by SCM changes since a base revision
    /// (owners of changed files plus all reverse dependencies)
    ChangedTargets(ci::ChangedTargetsArgs),
    /// Report `CheckViolationsInfo` violations for the given targets
    /// (exact-line annotations and inline PR comments with
    /// `--output github`)
    ReportChecks(ci::ReportChecksArgs),
}

#[derive(Subcommand)]
enum RustCommand {
    /// Generate a downloaded_rust_toolchain BUCK file from a rustup channel TOML
    Toolchain(rust::ToolchainArgs),
    /// Generate rust-analyzer's rust-project.json for buck targets using the
    /// buck-built sysroot (wraps upstream rust-project)
    RustProject(rust::RustProjectArgs),
    /// Clippy the given targets, showing errors inline. With `--fix`,
    /// apply machine-applicable suggestions, then re-check.
    Clippy(rust::ClippyArgs),
}

#[derive(Subcommand)]
enum CxxCommand {
    /// Generate a zig_cxx_toolchain BUCK file from the Zig download index
    Toolchain(cxx_toolchain::ToolchainArgs),
}

#[derive(Subcommand)]
enum PythonCommand {
    /// Generate a python toolchain BUCK file
    Toolchain(python::toolchain::ToolchainArgs),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let x = 3.14;
    let y = 1_f64 / x;
    let cli = Cli::parse();
    match cli.command {
        Command::Update(args) => update::run(args).await,
        Command::Buck {
            command: BuckCommand::Update(args),
        } => buck::run(args).await,
        Command::Ci {
            command: CiCommand::ChangedTargets(args),
        } => ci::run(args),
        Command::Ci {
            command: CiCommand::ReportChecks(args),
        } => ci::report_checks(args),
        Command::Rust {
            command: RustCommand::Toolchain(args),
        } => rust::generate(args).await,
        Command::Rust {
            command: RustCommand::RustProject(args),
        } => rust::rust_project(args),
        Command::Rust {
            command: RustCommand::Clippy(args),
        } => rust::clippy(args),
        Command::Cxx {
            command: CxxCommand::Toolchain(args),
        } => cxx_toolchain::generate(args).await,
        Command::Python {
            command: PythonCommand::Toolchain(args),
        } => python::toolchain::generate(args).await,
        Command::Reapid(args) => reapid::run(args).await,
        Command::Node { command } => command.run().await,
    }
}
