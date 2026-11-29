"""Generic check-violation reports shared by every language's `*-check` rule.

A `*-check` rule (e.g. `rust_check`) gates on its language's linters as
a `buck test`, and reports *what* failed through `CheckViolationsInfo`
so CI can annotate the exact lines instead of dumping test logs:

* the rule produces each backing tool's **structured output** as an
  action artifact (clippy's `clippy.json`, `rustfmt --emit json`, ... —
  never parsed test logs), and publishes them here;
* the [`collect_check_violations.bxl`](./collect_check_violations.bxl)
  BXL collects those artifacts for any mix of targets and prints one
  `<label> <tool> <format> <path>` line per report;
* `buckshot ci report-checks` reads the lines, normalizes every format
  into the standard violation schema below, and reports it — GitHub
  `file,line` annotations plus inline PR review comments carrying the
  explanation and the suggested fix, or JSONL for other consumers
  (e.g. editor integrations).

Adding a language means producing its tool's structured output from a
buck action, adding one `struct(tool, format, output)` entry here, and
teaching the reporter to normalize that `format`. The envelope, the
BXL, and the GitHub reporting stay untouched.

Concretely, a python check would run `ruff check --output-format json`
as an action — its objects already carry `code`, `message`, `filename`,
1-based `location`/`end_location`, and a `fix` with `applicability`
(`safe` maps to the standard schema's `suggestion`) — publish it as
`struct(tool = "ruff", format = "ruff-json", output = ...)`, and add a
`ruff-json` parser to `buckshot ci report-checks` mapping those fields.
"""

# One backing tool's structured report. `output` is the tool-native
# structured artifact (NOT test output): `clippy-json` is rustc's
# per-line JSON diagnostics, `rustfmt-json` is `rustfmt --emit json`,
# `ruff-json` will be `ruff --output-format json`. The reporter owns
# the `format` vocabulary and normalizes each entry into one shared
# violation schema.
# `reports` is a list of `struct(tool, format, output)`, one per
# backing tool: `tool` names the linter (`clippy`, `rustfmt`, `ruff`,
# ...), `format` names the schema of `output` (`clippy-json`,
# `rustfmt-json`, `ruff-json`, ...), and `output` is the tool-native
# structured output artifact.
CheckViolationsInfo = provider(fields = ["reports"])

# The standard violation schema the reporter normalizes every `format`
# into (one JSON object per line with `ci report-checks --output json`,
# one annotation + at most one inline comment with `--output github`):
#
# ```json
# {
#   "tool": "clippy",
#   "rule": "clippy::approx_constant",
#   "url": "https://rust-lang.github.io/rust-clippy/rust-1.99.0/index.html#approx_constant",
#   "message": "approximate value of `f{32, 64}::consts::PI` found",
#   "path": "buckshot/src/main.rs",
#   "line": 107, "end_line": 107,
#   "col": 13, "end_col": 17,
#   "suggestion": "std::f64::consts::PI",
#   "suggestion_whole_lines": false,
#   "explanation": ["consider using the constant directly"],
#   "target": "buckshot//buckshot:buckshot-check"
# }
# ```
#
# * `tool`/`rule` identify the linter and the lint (`rustfmt` for both
#   when rustfmt is the tool).
# * `url` is the lint's documentation page when the tool names one,
#   else null — the review comment's "details" link lands here, and on
#   the CI run otherwise.
# * `message` is the human-readable diagnostic; `explanation` carries
#   the tool's notes (clippy's `note`/`help` children, ...), possibly
#   empty.
# * `path` is project-relative; `line`/`end_line` are 1-based (`0`
#   means the tool gave no line — the violation still reports, without
#   a line reference). `col`/`end_col` are 1-based (`0` when the tool
#   reports lines only, like rustfmt).
# * `suggestion` is the tool's machine-applicable replacement text
#   when it has one, else null. `suggestion_whole_lines` tells whether
#   it exactly replaces the violation's line range (verified against
#   the file for byte ranges, structural for line ranges): only then
#   does the review comment render an apply button.
# * `target` is the `*-check` label the violation was collected from.
