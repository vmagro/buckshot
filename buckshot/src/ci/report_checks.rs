//! `ci report-checks`: report `CheckViolationsInfo` violations.
//!
//! Runs the `collect_check_violations` BXL — which materializes every
//! `*-check` target's structured tool outputs (clippy's `clippy.json`,
//! `rustfmt --emit json`, ...) through its `CheckViolationsInfo`
//! provider — normalizes each format into one shared violation schema
//! (see `scripts/check_violations.bzl`), and reports the violations:
//!
//! ```sh
//! buckshot ci report-checks $(buckshot ci changed-targets)
//! buckshot ci report-checks --output json //... > violations.jsonl
//! ```
//!
//! With `--output github`, every violation prints as a `file,line`
//! check annotation (plus inline PR review comments when a PR context
//! exists) and the violation count is recorded into `--github-output`
//! — this is what CI runs after `buck2 test`, so a failing `*-check`
//! test also marks the exact lines. With `--output json`, violations
//! print as JSONL (one object per line) for other consumers. `--output
//! local` prints human-readable lines and never touches the network.
//!
//! Adding a language means adding its `format` parser here (`parse_*`)
//! plus its `tool` name in the suggestion-fence map; the BXL and the
//! GitHub reporting stay untouched.

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;

use anyhow::Context;
use clap::Args;

use crate::ci::Scm;
use crate::ci::project_root;
use crate::ci::resolve_buck2;

#[derive(Args)]
pub struct ReportChecksArgs {
    /// Target labels or patterns to report on (e.g. `tests//rust/...`).
    /// Only targets publishing `CheckViolationsInfo` (a `*-check` rule)
    /// produce reports; every other target is skipped, so a mixed
    /// change-affected set feeds in directly.
    #[arg(required = true)]
    targets: Vec<String>,

    /// `buck2` executable to invoke for the BXL query. A bare name
    /// (`buck2`) resolves through PATH; a relative path with
    /// directories (`./buck2`) resolves against the project root, so it
    /// works whatever the caller's cwd is.
    #[arg(long, default_value = "buck2")]
    buck2: String,

    /// BXL function materializing check reports through the
    /// `CheckViolationsInfo` provider. Defaults to the script shipped
    /// in this repo's `buckshot` cell; override when the cell lives
    /// under another name in a consumer repo.
    #[arg(
        long,
        default_value = "buckshot//scripts/collect_check_violations.bxl:collect"
    )]
    bxl: String,

    /// How to report the violations. `local` prints human-readable
    /// lines; `github` prints `file,line` check annotations (plus
    /// inline PR review comments, unless disabled) and records the
    /// violation count into `--github-output`; `json` prints the
    /// standard violation schema as JSONL for other consumers.
    #[arg(long, value_enum, default_value_t = Output::Local)]
    output: Output,

    /// Post inline PR review comments on the exact lines flagged, when
    /// a PR context is available and the `gh` CLI plus
    /// `pull-requests: write` are present. Failures warn but never fail
    /// the run. Only meaningful with `--output github`.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    inline_comments: bool,

    /// Where to append the `violations` action output. Under `buck2
    /// run` the environment is scrubbed, so the action passes its own
    /// `$GITHUB_OUTPUT` through here instead of relying on the variable
    /// reaching the binary. Falls back to `$GITHUB_OUTPUT` when set,
    /// and does nothing otherwise. Only meaningful with
    /// `--output github`.
    #[arg(long)]
    github_output: Option<PathBuf>,
}

/// Reporting mode for check violations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
enum Output {
    /// Human-readable: one line per violation to stdout.
    #[default]
    Local,
    /// GitHub Actions: `file,line` annotations, optional inline PR
    /// review comments, and the violation count via `GITHUB_OUTPUT`.
    Github,
    /// Standard violation schema as JSONL to stdout.
    Json,
}

/// One normalized violation: the shared schema from
/// `scripts/check_violations.bzl` every tool format maps into.
#[derive(Debug, Clone, serde::Serialize)]
struct Violation {
    tool: String,
    rule: String,
    message: String,
    path: String,
    line: usize,
    end_line: usize,
    col: usize,
    end_col: usize,
    suggestion: Option<String>,
    explanation: Vec<String>,
    target: String,
}

/// One materialized tool report: which check target it came from, in
/// which tool-native format, at which artifact path.
struct ReportRef {
    target: String,
    tool: String,
    format: String,
    path: PathBuf,
}

pub fn report_checks(args: ReportChecksArgs) -> anyhow::Result<()> {
    let root = project_root(Scm::Auto)?;
    let buck2 = resolve_buck2(&root, &args.buck2);
    // The action passes its own `$GITHUB_OUTPUT` explicitly because
    // `buck2 run` scrubs the binary's environment.
    let github_output = args.github_output.clone().or_else(|| {
        std::env::var("GITHUB_OUTPUT")
            .ok()
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    });
    let refs = materialize(&buck2, &args.bxl, &root, &args.targets)?;
    if refs.is_empty() {
        eprintln!("no check reports to analyze");
        if args.output == Output::Github {
            write_github_outputs(0, github_output.as_deref())?;
        }
        return Ok(());
    }
    let violations = load_violations(&root, &refs)?;
    match args.output {
        Output::Local => {
            if violations.is_empty() {
                eprintln!("checks clean ({} report(s) analyzed)", refs.len());
            } else {
                for violation in &violations {
                    print_local(violation);
                }
            }
        }
        Output::Json => {
            for violation in &violations {
                println!(
                    "{}",
                    serde_json::to_string(violation).context("serializing violation")?
                );
            }
        }
        Output::Github => {
            return github_report(&violations, args.inline_comments, github_output.as_deref());
        }
    }
    if violations.is_empty() {
        Ok(())
    } else {
        anyhow::bail!(
            "checks failed with {} violation(s) in {} report(s)",
            violations.len(),
            refs.len()
        )
    }
}

/// Run the BXL (which builds the reports as it materializes them) and
/// parse its `<label> <tool> <format> <path>` lines.
fn materialize(
    buck2: &str,
    bxl: &str,
    root: &Path,
    targets: &[String],
) -> anyhow::Result<Vec<ReportRef>> {
    let mut command = Command::new(buck2);
    command.current_dir(root).arg("bxl").arg(bxl).arg("--");
    // The BXL declares `targets` as `cli_args.list(cli_args.string())`,
    // which takes space-separated values after the flag.
    command.arg("--targets");
    for target in targets {
        command.arg(target);
    }
    let output = command
        .stdout(Stdio::piped())
        .output()
        .with_context(|| format!("running `{buck2} bxl {bxl}`"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("`{buck2} bxl {bxl}` failed:\n{stderr}");
    }
    // BXL progress goes to stderr; surface it for diagnosability.
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    Ok(parse_bxl_lines(
        &String::from_utf8(output.stdout).context("non-UTF-8 BXL output")?,
    ))
}

/// One `<label> <tool> <format> <path>` line per report; blank lines
/// carry no result. The label is the BXL's configured label
/// (`label (platform#hash)`), so it may itself contain spaces — split
/// from the right instead: the tool and format contain no spaces, the
/// path is the whole remainder, and the configuration suffix is then
/// stripped back to the unconfigured label.
fn parse_bxl_lines(output: &str) -> Vec<ReportRef> {
    let mut refs = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.rsplitn(4, ' ');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(path), Some(format), Some(tool), Some(label))
                if !label.is_empty()
                    && !tool.is_empty()
                    && !format.is_empty()
                    && !path.is_empty() =>
            {
                refs.push(ReportRef {
                    target: strip_configuration(label),
                    tool: tool.to_string(),
                    format: format.to_string(),
                    path: PathBuf::from(path),
                });
            }
            _ => eprintln!("warning: ignoring malformed BXL line: {line}"),
        }
    }
    refs
}

/// The BXL prints configured labels (`cell//path:name
/// (platform#hash)`); the parenthesized suffix is analysis
/// configuration, not part of the label. Target labels contain no
/// spaces, so the first ` (` starts the suffix.
fn strip_configuration(label: &str) -> String {
    match label.find(" (") {
        Some(index) => label[..index].to_string(),
        None => label.to_string(),
    }
}

/// Read every materialized report, normalizing each into violations.
/// Unknown formats warn and are skipped, so a new language's reports
/// never break the reporter before its parser lands.
fn load_violations(root: &Path, refs: &[ReportRef]) -> anyhow::Result<Vec<Violation>> {
    let mut violations = Vec::new();
    for report in refs {
        let parsed = match report.format.as_str() {
            "clippy-json" => read_clippy_json(root, &report.path, &report.target)
                .with_context(|| format!("reading {}", report.path.display()))?,
            "rustfmt-json" => read_rustfmt_json(root, &report.path, &report.target)
                .with_context(|| format!("reading {}", report.path.display()))?,
            format => {
                eprintln!(
                    "warning: unknown check format {format} (tool {}) from {} (skipping {})",
                    report.tool,
                    report.target,
                    report.path.display(),
                );
                continue;
            }
        };
        violations.extend(parsed);
    }
    violations.sort_by_key(|a| (a.path.clone(), a.line, a.col));
    Ok(violations)
}

/// Project-relative form of a tool-reported path: clippy already
/// reports project-relative paths, while rustfmt records the path it
/// was invoked with (absolute, under the checkout). Resolve both
/// against the project root; paths outside the checkout keep their
/// raw form.
fn normalize_path(root: &Path, raw: &str) -> String {
    let joined = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        root.join(raw)
    };
    let absolute = joined.canonicalize().unwrap_or(joined);
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    match absolute.strip_prefix(&canonical_root) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => raw.to_string(),
    }
}

/// A rustc JSON diagnostic. Only the fields normalization needs: level
/// for gating, spans for location, suggestions and children for the
/// reported fix and explanation.
#[derive(Debug, serde::Deserialize)]
struct Diagnostic {
    #[serde(default)]
    level: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    code: Option<DiagnosticCode>,
    #[serde(default)]
    spans: Vec<ClippySpan>,
    #[serde(default)]
    children: Vec<DiagnosticChild>,
}

#[derive(Debug, serde::Deserialize)]
struct DiagnosticCode {
    #[serde(default)]
    code: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct DiagnosticChild {
    #[serde(default)]
    message: String,
    #[serde(default)]
    spans: Vec<ClippySpan>,
}

#[derive(Debug, serde::Deserialize)]
struct ClippySpan {
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    line_start: usize,
    #[serde(default)]
    line_end: usize,
    #[serde(default)]
    column_start: usize,
    #[serde(default)]
    column_end: usize,
    #[serde(default)]
    is_primary: bool,
    #[serde(default)]
    suggested_replacement: Option<String>,
    #[serde(default)]
    suggestion_applicability: Option<String>,
    #[serde(default)]
    expansion: Option<serde_json::Value>,
}

/// One JSON diagnostics object per line; malformed lines warn and are
/// skipped (mirroring `rust clippy`). Only error-level diagnostics
/// become violations: the toolchain's `-D warnings` promotes lints
/// into errors, so warnings here are either allowed or already gated.
fn read_clippy_json(root: &Path, path: &Path, target: &str) -> anyhow::Result<Vec<Violation>> {
    let body = std::fs::read_to_string(path)?;
    let mut violations = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match parse_diagnostic_line(line) {
            Some(diagnostic) => violations.extend(clippy_violation(root, &diagnostic, target)),
            None => eprintln!(
                "warning: ignoring malformed diagnostic line in {}",
                path.display()
            ),
        }
    }
    Ok(violations)
}

fn parse_diagnostic_line(line: &str) -> Option<Diagnostic> {
    serde_json::from_str(line).ok()
}

/// An error diagnostic becomes one violation at its primary span
/// (first span when no span is primary). Spanless diagnostics (e.g.
/// "aborting due to N previous errors") have no location and are
/// skipped.
fn clippy_violation(root: &Path, diagnostic: &Diagnostic, target: &str) -> Option<Violation> {
    if diagnostic.level != "error" {
        return None;
    }
    let span = diagnostic
        .spans
        .iter()
        .find(|span| span.is_primary)
        .or_else(|| diagnostic.spans.first())?;
    if span.file_name.is_empty() || span.line_start == 0 {
        return None;
    }
    let code = diagnostic
        .code
        .as_ref()
        .and_then(|code| code.code.as_deref())
        .unwrap_or("clippy");
    Some(Violation {
        tool: "clippy".to_string(),
        rule: code.to_string(),
        message: diagnostic.message.clone(),
        path: normalize_path(root, &span.file_name),
        line: span.line_start,
        end_line: span.line_end.max(span.line_start),
        col: span.column_start,
        end_col: span.column_end,
        suggestion: clippy_suggestion(diagnostic),
        explanation: diagnostic
            .children
            .iter()
            .map(|child| child.message.clone())
            .filter(|message| !message.is_empty())
            .collect(),
        target: target.to_string(),
    })
}

/// The first machine-applicable suggestion in the diagnostic or its
/// children; suggestions inside macro expansions never apply cleanly
/// and are skipped.
fn clippy_suggestion(diagnostic: &Diagnostic) -> Option<String> {
    diagnostic
        .spans
        .iter()
        .chain(
            diagnostic
                .children
                .iter()
                .flat_map(|child| child.spans.iter()),
        )
        .find_map(|span| {
            if span.suggestion_applicability.as_deref() != Some("MachineApplicable")
                || span.expansion.is_some()
            {
                return None;
            }
            span.suggested_replacement.clone()
        })
}

/// One `rustfmt --emit json` report: an array with one entry per file
/// that differs, each carrying line-ranged mismatches plus the
/// expected replacement text.
#[derive(Debug, serde::Deserialize)]
struct RustfmtFile {
    #[serde(default)]
    name: String,
    #[serde(default)]
    mismatches: Vec<RustfmtMismatch>,
}

#[derive(Debug, serde::Deserialize)]
struct RustfmtMismatch {
    #[serde(default)]
    original_begin_line: usize,
    #[serde(default)]
    original_end_line: usize,
    #[serde(default)]
    expected: String,
}

fn read_rustfmt_json(root: &Path, path: &Path, target: &str) -> anyhow::Result<Vec<Violation>> {
    let body = std::fs::read_to_string(path)?;
    let files: Vec<RustfmtFile> = serde_json::from_str(body.trim()).unwrap_or_else(|_| {
        eprintln!(
            "warning: ignoring malformed rustfmt report in {}",
            path.display()
        );
        Vec::new()
    });
    Ok(files
        .iter()
        .flat_map(|file| {
            file.mismatches
                .iter()
                .map(|mismatch| rustfmt_violation(root, &file.name, mismatch, target))
        })
        .collect())
}

fn rustfmt_violation(
    root: &Path,
    name: &str,
    mismatch: &RustfmtMismatch,
    target: &str,
) -> Violation {
    let (begin, end) = (
        mismatch.original_begin_line.max(1),
        mismatch.original_end_line.max(mismatch.original_begin_line),
    );
    let range = if begin == end {
        format!("line {begin} differs")
    } else {
        format!("lines {begin}–{end} differ")
    };
    Violation {
        tool: "rustfmt".to_string(),
        rule: "rustfmt".to_string(),
        message: format!("file is not formatted according to rustfmt ({range})"),
        path: normalize_path(root, name),
        line: begin,
        end_line: end.max(begin),
        col: 0,
        end_col: 0,
        suggestion: Some(mismatch.expected.clone()),
        explanation: Vec::new(),
        target: target.to_string(),
    }
}

/// One human-readable line per violation, with the explanation and
/// the suggested fix (when the tool offers one) below it.
fn print_local(violation: &Violation) {
    let location = if violation.line == 0 {
        violation.path.clone()
    } else if violation.col == 0 {
        format!("{}:{}", violation.path, violation.line)
    } else {
        format!("{}:{}:{}", violation.path, violation.line, violation.col)
    };
    println!(
        "{location}: [{}/{}] {}",
        violation.tool, violation.rule, violation.message
    );
    for line in &violation.explanation {
        println!("  = {line}");
    }
    if let Some(suggestion) = &violation.suggestion {
        println!("  suggestion:");
        for line in suggestion.lines() {
            println!("    {line}");
        }
    }
}

/// Print `file,line` annotations for every violation, post inline PR
/// review comments when possible, record the violation count, and
/// fail when any violation was found.
fn github_report(
    violations: &[Violation],
    inline_comments: bool,
    github_output: Option<&Path>,
) -> anyhow::Result<()> {
    for violation in violations {
        println!("{}", annotation(violation));
    }
    if inline_comments && !violations.is_empty() {
        post_inline_comments(violations);
    }
    write_github_outputs(violations.len(), github_output)?;
    if violations.is_empty() {
        eprintln!("checks clean");
        Ok(())
    } else {
        eprintln!("checks failed with {} violation(s)", violations.len());
        anyhow::bail!("checks failed with {} violation(s)", violations.len())
    }
}

/// A `::error` workflow command. GitHub renders the `file,line` form
/// inline on the exact lines, in PR diffs and on push commit pages.
fn annotation(violation: &Violation) -> String {
    let mut location = String::new();
    if !violation.path.is_empty() && violation.line != 0 {
        location = format!(
            " file={},line={},endLine={}",
            violation.path,
            violation.line,
            violation.end_line.max(violation.line)
        );
        if violation.col != 0 {
            location.push_str(&format!(
                ",col={},endColumn={}",
                violation.col,
                violation.end_col.max(violation.col)
            ));
        }
    }
    format!(
        "::error{location},title={}::{}",
        escape(&format!("{}/{}", violation.tool, violation.rule)),
        escape(&violation.message),
    )
}

fn escape(text: &str) -> String {
    text.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// Append the `violations` action output to `path` (the action's
/// `$GITHUB_OUTPUT`, passed explicitly since `buck2 run` scrubs the
/// environment). A missing path means a plain local run: nothing to
/// record. Only the count is recorded here: the tested-target outputs
/// belong to the enclosing test step, which must not be clobbered.
fn write_github_outputs(count: usize, path: Option<&Path>) -> anyhow::Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    use std::io::Write;
    file.write_all(format!("violations={count}\n").as_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// PR review-comment context: the repo, the PR number, and the commit
/// the comments attach to.
struct PrContext {
    repo: String,
    number: String,
    sha: String,
}

fn pr_context() -> Option<PrContext> {
    let repo = std::env::var("GH_REPOSITORY")
        .ok()
        .filter(|s| !s.is_empty())?;
    if std::env::var("GH_EVENT_NAME").as_deref() == Ok("pull_request") {
        // The tested commit on PR events is the PR head: the default
        // merge-commit checkout is not part of the PR, so review
        // comments must name the head SHA, not `github.sha`.
        let number = std::env::var("GH_PR_NUMBER")
            .ok()
            .filter(|s| !s.is_empty())?;
        let sha = std::env::var("GH_HEAD_SHA")
            .ok()
            .filter(|s| !s.is_empty())?;
        return Some(PrContext { repo, number, sha });
    }
    // Pushes (and manual runs) have no PR number in the event: comment
    // only when exactly one open PR contains the pushed SHA.
    let sha = std::env::var("GH_HEAD_SHA")
        .ok()
        .filter(|s| !s.is_empty())?;
    let pulls = gh_api(&[
        format!("repos/{repo}/commits/{sha}/pulls"),
        "--jq".to_string(),
        "[.[] | select(.state == \"open\") | .number]".to_string(),
    ])?;
    match pick_associated_pr(&pulls) {
        Some(number) => Some(PrContext {
            repo,
            number: number.to_string(),
            sha,
        }),
        None => {
            eprintln!(
                "no PR context for inline comments (push without an associated open PR): annotations above still mark the exact lines"
            );
            None
        }
    }
}

/// The associated-PR lookup succeeds with exactly one open PR:
/// zero means a bare push, several means ambiguous.
fn pick_associated_pr(pulls: &serde_json::Value) -> Option<u64> {
    let numbers: Vec<u64> = serde_json::from_value(pulls.clone()).ok()?;
    if numbers.len() == 1 {
        Some(numbers[0])
    } else {
        None
    }
}

/// `gh api ...`, returning parsed JSON or None on any failure
/// (missing `gh`, no network, non-zero exit, unparsable output).
fn gh_api(args: &[String]) -> Option<serde_json::Value> {
    let output = Command::new("gh").arg("api").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

fn gh_available() -> bool {
    Command::new("gh")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Post one inline review comment per violation. Best-effort:
/// failures warn but never fail the run.
fn post_inline_comments(violations: &[Violation]) {
    let Some(context) = pr_context() else {
        return;
    };
    if !gh_available() {
        eprintln!("warning: `gh` not found, skipping inline PR comments");
        return;
    }
    let existing = fetch_comments(&context);
    let run_url = std::env::var("GH_RUN_URL").unwrap_or_default();
    for violation in violations {
        if violation.line == 0 {
            continue;
        }
        if already_commented(&existing, violation) {
            continue;
        }
        post_comment(&context, &run_url, violation);
    }
}

#[derive(Debug, serde::Deserialize)]
struct ExistingComment {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    line: Option<usize>,
    #[serde(default)]
    body: Option<String>,
}

fn fetch_comments(context: &PrContext) -> Vec<ExistingComment> {
    let comments = gh_api(&[
        format!("repos/{}/pulls/{}/comments", context.repo, context.number),
        "--paginate".to_string(),
        "--jq".to_string(),
        "[.[] | {path: .path, line: .line, body: .body}]".to_string(),
    ])
    .and_then(|value| serde_json::from_value(value).ok());
    comments.unwrap_or_default()
}

const COMMENT_MARKER: &str = "buckshot-checks";

fn comment_marker(violation: &Violation) -> String {
    format!(
        "<!-- {COMMENT_MARKER}:{}:{} -->",
        violation.tool, violation.rule
    )
}

fn comment_body(violation: &Violation, run_url: &str) -> String {
    let mut body = format!(
        "**`{}`** ({}) — {}\n",
        violation.rule, violation.tool, violation.message
    );
    for line in &violation.explanation {
        body.push_str(&format!("\n{line}\n"));
    }
    if let Some(suggestion) = &violation.suggestion {
        body.push_str(&format!(
            "\n```{}\n{}\n```\n",
            suggestion_fence(violation),
            suggestion.trim_end_matches('\n'),
        ));
    }
    body.push_str("\n<sub>Reported by `buckshot ci report-checks`");
    if !run_url.is_empty() {
        body.push_str(&format!(" · [run]({run_url})"));
    }
    body.push_str("</sub>\n");
    body.push_str(&comment_marker(violation));
    body
}

/// The suggestion fence: `suggestion` renders GitHub's apply button,
/// which replaces exactly the commented lines — so only rustfmt
/// suggestions covering whole lines qualify (its replacement text
/// spans exactly the reported range when the line counts match).
/// Every other suggestion (clippy's byte-range edits, mismatched
/// rustfmt hunks, future tools) renders as a plain code fence in the
/// tool's language instead of a button that would corrupt the file.
fn suggestion_fence(violation: &Violation) -> &'static str {
    if violation.tool != "rustfmt" {
        return "rust";
    }
    let suggestion_lines = violation
        .suggestion
        .as_deref()
        .unwrap_or("")
        .lines()
        .count();
    let covered_lines = violation.end_line.saturating_sub(violation.line) + 1;
    if suggestion_lines == covered_lines && covered_lines > 0 {
        "suggestion"
    } else {
        "rust"
    }
}

/// An identical marker comment already on this path and line: don't
/// re-post on every push.
fn already_commented(comments: &[ExistingComment], violation: &Violation) -> bool {
    let marker = comment_marker(violation);
    comments.iter().any(|comment| {
        comment.path.as_deref() == Some(violation.path.as_str())
            && comment.line == Some(violation.line)
            && comment
                .body
                .as_deref()
                .is_some_and(|body| body.contains(&marker))
    })
}

fn post_comment(context: &PrContext, run_url: &str, violation: &Violation) {
    let mut args = vec![
        format!("repos/{}/pulls/{}/comments", context.repo, context.number),
        "-f".to_string(),
        format!("commit_id={}", context.sha),
        "-f".to_string(),
        format!("path={}", violation.path),
        "-f".to_string(),
        format!("line={}", violation.line),
        "-f".to_string(),
        "side=RIGHT".to_string(),
        "-f".to_string(),
        "subject_type=line".to_string(),
        "-f".to_string(),
        format!("body={}", comment_body(violation, run_url)),
    ];
    if violation.end_line != violation.line {
        args.push("-f".to_string());
        args.push(format!("start_line={}", violation.line));
        args.push("-f".to_string());
        args.push("start_side=RIGHT".to_string());
    }
    match Command::new("gh").arg("api").args(&args).output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let tail = String::from_utf8_lossy(&output.stderr)
                .lines()
                .last()
                .unwrap_or("")
                .to_string();
            eprintln!(
                "warning: could not comment on {}:{} of PR #{} ({tail}); \
                is the line in the PR diff and does the token have pull-requests: write?",
                violation.path, violation.line, context.number,
            );
        }
        Err(error) => {
            eprintln!(
                "warning: could not run `gh api` to comment on PR #{}: {error}",
                context.number,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root() -> PathBuf {
        PathBuf::from("/repo")
    }

    fn diagnostic_json(
        level: &str,
        file: &str,
        line_start: usize,
        line_end: usize,
        col_start: usize,
        replacement: Option<&str>,
        applicability: Option<&str>,
    ) -> String {
        let span = serde_json::json!({
            "file_name": file,
            "byte_start": 0,
            "byte_end": 1,
            "line_start": line_start,
            "line_end": line_end,
            "column_start": col_start,
            "column_end": col_start + 1,
            "is_primary": true,
            "suggested_replacement": replacement,
            "suggestion_applicability": applicability,
            "expansion": null,
        });
        serde_json::json!({
            "level": level,
            "message": "test diagnostic",
            "code": {"code": "clippy::test", "explanation": null},
            "spans": [span],
            "children": [],
        })
        .to_string()
    }

    fn violation(tool: &str, rule: &str, path: &str, line: usize, end_line: usize) -> Violation {
        Violation {
            tool: tool.to_string(),
            rule: rule.to_string(),
            message: "msg".to_string(),
            path: path.to_string(),
            line,
            end_line,
            col: 0,
            end_col: 0,
            suggestion: None,
            explanation: Vec::new(),
            target: "t//:c".to_string(),
        }
    }

    #[test]
    fn bxl_lines_split_label_tool_format_from_path() {
        let refs = parse_bxl_lines(
            "buckshot//buckshot:buckshot-check (buckshot//platforms:macos-arm64#abc123) clippy clippy-json buck-out/x/clippy.json\n\
             \n\
             tests//rust:hello-check rustfmt rustfmt-json buck-out/y/rustfmt.json\n",
        );
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].target, "buckshot//buckshot:buckshot-check");
        assert_eq!(refs[0].tool, "clippy");
        assert_eq!(refs[0].format, "clippy-json");
        assert_eq!(refs[0].path, PathBuf::from("buck-out/x/clippy.json"));
        assert_eq!(refs[1].target, "tests//rust:hello-check");
        // Malformed lines warn and are skipped.
        assert!(parse_bxl_lines("nospaceshere\n").is_empty());
        assert!(parse_bxl_lines("too few parts\n").is_empty());
    }

    #[test]
    fn configuration_suffix_strips_to_unconfigured_label() {
        assert_eq!(
            strip_configuration("a//b:c (d//e:f#123)"),
            "a//b:c".to_string()
        );
        assert_eq!(strip_configuration("a//b:c"), "a//b:c".to_string());
    }

    #[test]
    fn clippy_errors_normalize_and_warnings_skip() {
        let root = test_root();
        let error =
            parse_diagnostic_line(&diagnostic_json("error", "a.rs", 3, 5, 9, None, None)).unwrap();
        let violation = clippy_violation(&root, &error, "t//:c").unwrap();
        assert_eq!(violation.tool, "clippy");
        assert_eq!(violation.rule, "clippy::test");
        assert_eq!(violation.line, 3);
        assert_eq!(violation.end_line, 5);
        assert_eq!(violation.col, 9);
        let warning =
            parse_diagnostic_line(&diagnostic_json("warning", "a.rs", 3, 5, 9, None, None))
                .unwrap();
        assert!(clippy_violation(&root, &warning, "t//:c").is_none());
        let spanless = Diagnostic {
            level: "error".to_string(),
            message: "aborting".to_string(),
            code: None,
            spans: vec![],
            children: vec![],
        };
        assert!(clippy_violation(&root, &spanless, "t//:c").is_none());
        assert!(parse_diagnostic_line("not json").is_none());
    }

    #[test]
    fn clippy_suggestion_and_explanation_carry_over() {
        let root = test_root();
        let mut raw: serde_json::Value = serde_json::from_str(&diagnostic_json(
            "error",
            "a.rs",
            1,
            1,
            1,
            Some("_y"),
            Some("MachineApplicable"),
        ))
        .unwrap();
        raw["children"] = serde_json::json!([
            {"message": "consider the constant directly", "spans": []},
            {"message": "", "spans": []},
        ]);
        let diagnostic: Diagnostic = serde_json::from_value(raw).unwrap();
        let violation = clippy_violation(&root, &diagnostic, "t//:c").unwrap();
        assert_eq!(violation.suggestion.as_deref(), Some("_y"));
        assert_eq!(
            violation.explanation,
            vec!["consider the constant directly".to_string()]
        );
    }

    #[test]
    fn rustfmt_mismatches_become_line_violations() {
        let root = test_root();
        let mismatch = RustfmtMismatch {
            original_begin_line: 12,
            original_end_line: 14,
            expected: "fn f() {\n}\n".to_string(),
        };
        let violation = rustfmt_violation(&root, "/repo/tests/rust/main.rs", &mismatch, "t//:c");
        assert_eq!(violation.tool, "rustfmt");
        assert_eq!(violation.rule, "rustfmt");
        assert_eq!(violation.path, "tests/rust/main.rs");
        assert_eq!((violation.line, violation.end_line), (12, 14));
        assert!(violation.message.contains("lines 12–14 differ"));
    }

    #[test]
    fn annotations_escape_and_carry_columns() {
        let mut v = violation("clippy", "clippy::x", "a.rs", 3, 5);
        v.message = "a 100% broken\nthing".to_string();
        v.col = 9;
        v.end_col = 10;
        assert_eq!(
            annotation(&v),
            "::error file=a.rs,line=3,endLine=5,col=9,endColumn=10,title=clippy/clippy::x::a 100%25 broken%0Athing",
        );
        let lineless = violation("rustfmt", "rustfmt", "a.rs", 0, 0);
        assert_eq!(annotation(&lineless), "::error,title=rustfmt/rustfmt::msg",);
    }

    #[test]
    fn suggestion_fence_only_for_whole_line_rustfmt() {
        let mut v = violation("rustfmt", "rustfmt", "a.rs", 12, 14);
        v.suggestion = Some("fn f() {\n}\n".to_string());
        // 2 suggestion lines vs 3 covered lines: plain fence.
        assert_eq!(suggestion_fence(&v), "rust");
        v.suggestion = Some("fn f() {\n    x();\n}\n".to_string());
        assert_eq!(suggestion_fence(&v), "suggestion");
        let mut clippy = violation("clippy", "clippy::x", "a.rs", 3, 3);
        clippy.suggestion = Some("_y".to_string());
        // Never a button for byte-range edits.
        assert_eq!(suggestion_fence(&clippy), "rust");
    }

    #[test]
    fn comment_body_links_run_and_marks_code() {
        let mut v = violation("clippy", "clippy::x", "a.rs", 3, 3);
        v.message = "boom".to_string();
        v.explanation = vec!["why".to_string()];
        v.suggestion = Some("fix".to_string());
        let body = comment_body(&v, "http://run/1");
        assert!(body.contains("**`clippy::x`** (clippy) — boom"));
        assert!(body.contains("why"));
        assert!(body.contains("```rust\nfix\n```"));
        assert!(body.contains("[run](http://run/1)"));
        assert!(body.contains(&comment_marker(&v)));
        assert!(!comment_body(&v, "").contains("[run]("));
    }

    #[test]
    fn identical_marker_comments_are_skipped() {
        let v = violation("rustfmt", "rustfmt", "a.rs", 3, 3);
        let comments = vec![ExistingComment {
            path: Some("a.rs".to_string()),
            line: Some(3),
            body: Some(format!("old {}", comment_marker(&v))),
        }];
        assert!(already_commented(&comments, &v));
        assert!(!already_commented(
            &comments,
            &violation("rustfmt", "rustfmt", "a.rs", 4, 4)
        ));
        assert!(!already_commented(
            &comments,
            &violation("clippy", "clippy::x", "a.rs", 3, 3)
        ));
    }

    #[test]
    fn associated_pr_needs_exactly_one_open() {
        assert_eq!(pick_associated_pr(&serde_json::json!([7])), Some(7));
        assert_eq!(pick_associated_pr(&serde_json::json!([])), None);
        assert_eq!(pick_associated_pr(&serde_json::json!([7, 8])), None);
    }

    #[test]
    fn github_outputs_record_only_the_count() {
        let path = std::env::temp_dir().join(format!(
            "buckshot-report-checks-outputs-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        write_github_outputs(3, Some(&path)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "violations=3\n");
        let _ = std::fs::remove_file(&path);
    }
}
