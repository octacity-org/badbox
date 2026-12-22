# Badbox

Deterministic bad-pattern detection for codebases.

Badbox lets a repository encode questionable engineering patterns as structural rules, then check
for them without an LLM. It reports evidence—where a pattern occurred, who owns it, and how often—
while leaving the decision to a developer or coding agent.

Badbox ships no default policies and performs no automatic rewriting. Each project owns its rules
under `.badbox/`.

Current npm version: `0.5.0`

Current rule format: `#badbox 1` (experimental)

## Contents

- [Install](#install)
- [Quick start](#quick-start)
- [How Badbox works](#how-badbox-works)
- [Write rules](#write-rules)
- [Capabilities](#capabilities)
- [Supported languages](#supported-languages)
- [CLI](#cli)
- [Programmatic API](#programmatic-api)
- [Architecture](#architecture)
- [Current boundaries](#current-boundaries)
- [Development](#development)
- [Releasing](#releasing)
- [License](#license)

## Install

Badbox requires [Bun](https://bun.sh/) 1.3.14 or newer.

Install it in a project:

```bash
bun add --dev badbox
```

Then run it through `bunx`:

```bash
bunx badbox check
```

You can also install the CLI globally:

```bash
bun add --global badbox
badbox check
```

Published packages include prebuilt native engines for these platforms:

| Platform | Architecture | Native package |
| --- | --- | --- |
| macOS | Apple Silicon | `badbox-darwin-arm64` |
| macOS | Intel | `badbox-darwin-x64` |
| Linux GNU | arm64 | `badbox-linux-arm64-gnu` |
| Linux GNU | x64 | `badbox-linux-x64-gnu` |
| Windows | x64 | `badbox-windows-x64` |

Installing from npm on a supported platform does not require a local Rust toolchain.

## Quick start

Run `create` from the root of the project you want to check:

```bash
bunx badbox create project-rules.badbox
```

Badbox creates `.badbox/project-rules.badbox` with the correct version header and an editable
example. Replace that example with a rule for your project:

```text
#badbox 1

rule rust/excessive-clones for rust {
  summary "Function contains more clone calls than the configured limit"
  param limit = 4

  find code(value) `value.clone()`
  group by nearest callable
  when count > limit

  report {
    severity warning
    message "Function contains excessive clone calls"
    evidence "clone call sites"
  }
}
```

Check the project:

```bash
bunx badbox check
```

Or check specific source roots while still loading rules from the project's `.badbox/` directory:

```bash
bunx badbox check src packages
```

A finding is an observation, so findings do not make the command fail. Invalid rules, invalid
input, unreadable files, I/O errors, and syntax diagnostics make the check incomplete and return a
nonzero exit code.

## How Badbox works

A rule selects syntax, assigns each match to an owner, applies structural conditions, counts the
remaining matches, and reports owners above a threshold.

```text
find -> where -> nearest owner -> distinct-range count -> threshold -> finding
```

This makes rules useful for patterns such as:

- excessive cloning, casting, unwrapping, or goroutine creation per function;
- syntax inside a loop or another structural boundary;
- an owner that contains or lacks supporting evidence;
- one statement following or preceding another in the same lexical block;
- repository-specific architectural patterns that should not reappear.

Badbox detects which supported languages occur under the requested source roots and runs only the
relevant rules.

## Write rules

The tiny DSL is the primary rule format. Every file starts with a version header:

```text
#badbox 1
```

### Structural captures

Names declared in `code(...)` become structural captures:

```text
find code(value) `value.clone()`
```

Undeclared identifiers remain literal source syntax. Captures can also be constrained by text:

```text
where text(method) in ["unwrap", "expect"]
```

Supported text operators are `==`, `!=`, `in`, `not in`, and `matches`.

### Structural relations

Rules can inspect containment and evidence around a selected match:

```text
where match inside any {
  node for_statement
  node while_statement
}

where group lacks any {
  code(ctx) `ctx.cancel()`
}
```

`group by nearest callable` ignores code outside functions. For scripts and module-level code, use
`group by nearest callable or file`, which assigns such matches to the whole file.

Ordering relations compare statements in the same nearest callable and lexical block:

```text
find code(statement) `statement.clearBindings()`
group by nearest callable

where match follows any {
  code(statement) `statement.reset()`
}
```

Repeating `statement` in both selectors requires the captured source text to be equal. Therefore,
`first.reset()` does not satisfy a later `second.clearBindings()` match. Intervening sibling
statements are allowed; nested callables and different branch, loop, switch, or error-handling
blocks remain separate. Write `any across nested blocks` to also order a statement against a block
nested in a later or earlier sibling statement, such as an `if` body. `if` and `else` branches still
never order against each other.

`not follows` and `not precedes` keep matches without such a statement, for example a lock with no
later unlock of the same receiver in the same block:

```text
find code(mutex) `mutex.lock()`
group by nearest callable

where match not precedes any {
  code(mutex) `mutex.unlock()`
}
```

Messages can include the observed count and parameter values:
`message "Callable has {count} clone calls (limit {limit})"`.

See the [tiny DSL reference](native/tiny-dsl/README.md) for the complete grammar, validation rules,
relations, parameters, and fixture declarations. Runnable DSL examples live under
[`examples/rules`](examples/rules); they are never loaded automatically.

## Capabilities

| Area | Supported today |
| --- | --- |
| Selection | Source-shaped `code(...)` patterns, optionally parsed in a context with `select`, and raw syntax-node kinds |
| Ownership | Nearest callable for Rust, Go, PowerShell, Zig, TypeScript, TSX, JavaScript, Python, Java, C, C++, C#, PHP, Lua, Kotlin, Swift, Dart, Bash, and Ruby, with an optional fallback to the file for top-level code; explicit nearest node kinds elsewhere |
| Capture predicates | `==`, `!=`, `in`, `not in`, and Rust-regex `matches` |
| Containment | `where match inside any\|all` and `where match not inside any\|all` |
| Owner evidence | `where group has any\|all` and `where group lacks any\|all` |
| Ordering | Statement-level `follows`, `precedes`, `not follows`, and `not precedes` within one callable and lexical block, optionally across nested blocks, and between top-level statements with `callable or file` |
| Aggregation | Distinct selected ranges counted per owner with strict `count > threshold` |
| Parameters | Rule-local scalar defaults with CLI and programmatic overrides; integers feed `count`, strings feed text conditions, and all can appear in messages |
| Suppressions | `badbox-ignore <rule-id>` comments on the line above an owner or its first match, counted in the output |
| New findings only | `--baseline-ref <ref>` hides findings that a git commit already has |
| Rule format | Tiny DSL, compiled to the Badbox Rule IR |
| Output | Deterministically ordered, bounded findings with exact total counts, line/column positions, byte offsets, JSON, and SARIF 2.1.0 |

## Supported languages

Badbox bundles 30 parsers.

The 28 ast-grep built-in languages are Bash, C, C++, C#, CSS, Dart, Elixir, Go, Haskell, HCL,
HTML, Java, JavaScript/JSX, JSON, Kotlin, Lua, Markdown, Nix, PHP, Python, Ruby, Rust, Scala,
Solidity, Swift, TSX, TypeScript, and YAML.

Badbox also statically links PowerShell and Zig parsers.

File extensions select relevant language rules. This is language detection, not framework,
dependency, build-configuration, or semantic type detection.

## CLI

```text
badbox create <name.badbox>
badbox check [path ...] [--rules <path>]... [--param <rule.name=value>]...
             [--max-findings <n>] [--json | --sarif] [--baseline-ref <ref>]
badbox test
badbox -v | --version
```

`-v` and `--version` print the installed package version.

### `create`

Creates `.badbox/<name.badbox>` with the current version header and a Rust example. The name may
include subdirectories under `.badbox/`. Badbox refuses absolute paths, parent traversal, names
without the `.badbox` suffix, and existing files.

### `check`

Recursively loads `.badbox` rule files from the current project's `.badbox/`
directory. With no source paths, it checks the current project. Explicit source paths narrow source
discovery but do not change where rules are loaded from.

Discovery respects ignore files and hidden paths, skips common build and vendor directories, and
does not follow nested symlinks.

Each finding prints as
`file:startLine:startColumn-endLine:endColumn (at anchorStartLine:anchorStartColumn-anchorEndLine:anchorEndColumn)`,
showing the owning scope range followed by the earliest matching evidence range. Lines and columns
are 1-based, columns count Unicode code points, and the end column is exclusive.

| Flag | Effect |
| --- | --- |
| `--rules <path>` | Load these rule files or directories instead of `.badbox/`. Repeatable. |
| `--param <rule.name=value>` | Override a rule parameter, such as `rust/excessive-clones.limit=4`. Digits are integers, `true`/`false` are booleans, and anything else is a string. Quote the value, as in `x/y.name="42"`, to force a string. Repeatable. |
| `--max-findings <n>` | Return at most `n` findings. The total count stays exact. The default is 10,000. |
| `--json` | Print one JSON document with findings, positions, byte offsets, counts, and diagnostics. |
| `--sarif` | Print one SARIF 2.1.0 document instead. Cannot be combined with `--json`. |
| `--baseline-ref <ref>` | Report only findings that the git commit `ref` does not have. |

#### SARIF

`--sarif` writes the format that GitHub code scanning and other SARIF viewers read:

```bash
bunx badbox check --sarif > badbox.sarif
```

Each result points at the finding's first match. File URIs are relative to the root of the git
repository that contains the current directory, or to the current directory outside a repository;
files outside that root keep an absolute URI. Severities map to `note`, `warning`, and `error`.
Diagnostics become error notifications, and the exit code is the same as without the flag.
`suppressedCount` is recorded as a number, without the individual findings.

`help` belongs to the rule in SARIF, so `{count}` stays a placeholder there. `docs` becomes `helpUri`
when it is an `http` or `https` URL and is appended to the help text otherwise.

Badbox does not write `partialFingerprints`. GitHub's `upload-sarif` action computes them from the
source; GitHub warns that uploading directly through its API without them can duplicate alerts.

#### Suppressions

A `badbox-ignore` comment on the line directly above an owner's first line, or directly above the
line of its first match, suppresses the listed rules for that owner:

```rust
// badbox-ignore rust/excessive-clones
fn build_request() { /* ... */ }
```

List several rule IDs separated by spaces or commas. A comment without a rule ID suppresses
nothing. Either comment hides the owner's whole finding, so for a finding owned by the file it also
covers later matches in the same file. Badbox matches the marker in the source text, not only in
comment nodes. Suppressed findings are not reported, but the summary line and JSON `suppressedCount`
count them.

#### Baseline

`--baseline-ref main` checks the same paths in a temporary `git worktree` of `main`, using the
current rules, and hides findings that already exist there. A finding already exists when the ref
has a finding of the same rule, in the same repository-relative file, whose owner has identical
source text. For a finding owned by the whole file, the first match's text is compared instead.
Moving code keeps a finding hidden; editing the compared text, renaming its file, or changing the
rule's parameters shows it again. The ref must exist locally, so shallow CI clones need enough
history. Both checks collect every finding before the `--max-findings` limit applies.

### `test`

Runs the `test` declarations in `.badbox` DSL rule files. Each test checks one fixture file against
its rule and compares the number of findings, and optionally the observed count of a single finding:

```text
test rust/excessive-clones "reports excessive clones" {
  input "fixtures/excessive.rs"
  expect {
    findings 1
    count 5
  }
}
```

`input` is relative to the rule file. Fixtures under `.badbox/` are hidden from `check`. The command
prints `PASS` or `FAIL` per test and exits nonzero when any test fails, when a rule file is invalid,
or when no tests are declared.

## Programmatic API

Use `badbox/checker` when another tool or coding agent needs structured results:

```ts
import { inspect, iterateFindings } from "badbox/checker";

const result = await inspect({
  paths: ["./src"],
  rulePaths: ["./.badbox"],
  parameters: {
    "rust/excessive-clones.limit": 6,
  },
  maxFindings: 1_000,
});

for (const finding of iterateFindings(result)) {
  console.log({
    rule: finding.rule.id,
    file: finding.file,
    line: finding.startLine,
    column: finding.startColumn,
    owner: [finding.ownerStart, finding.ownerEnd],
    observed: finding.observed,
    message: finding.message,
  });
}

if (result.diagnostics.length > 0) {
  console.error(result.diagnostics);
}
```

`testRules({ rulePaths })` runs DSL rule tests and returns one result per test with `passed`,
`expected`, and `actual` counts, or an `error` when the fixture could not be checked.

`inspect()` also accepts:

- `threshold` to replace every loaded rule's threshold;
- `profile: true` to include phase timings and cache/execution counters;
- `maxFindings` to bound returned records while retaining the exact `findingCount`.

Findings are stored as 15 `u32` values: file ID, rule ID, owner start and end byte offsets,
observed count, owner start/end line and column, and the finding's **anchor** (the first counted
match in the owner, smallest start offset with ties broken by smaller end: anchor start/end byte
offsets and anchor start/end line and column). File paths and rule metadata are
interned separately. Use `iterateFindings()` to decode the records without materializing another
result array; it also renders each finding's `message`. `suppressedCount` reports findings removed by
`badbox-ignore` comments.

## Architecture

```mermaid
flowchart TD
    CLI["CLI or TypeScript inspect()"]
    Native["Native N-API boundary"]
    Frontend["DSL frontend"]
    IR["Badbox Rule IR"]
    Plan["Per-language shared finder plan"]
    Parser["Tree-sitter parsing and bounded caches"]
    Match["ast-grep structural backend"]
    Eval["Ownership, relations, counting, thresholds"]
    Result["Compact findings and metadata"]

    CLI --> Native --> Frontend --> IR --> Plan --> Parser --> Match --> Eval --> Result
```

Parsing, matching, ownership, relational evaluation, counting, thresholds, and compact result
construction run in Rust. TypeScript invokes the native engine and decodes metadata.

Badbox owns the Rule IR and structural-backend interface; ast-grep is an implementation detail.
Identical primary and relational selectors are interned across a language plan and dispatched once
per relevant AST node. Rule-specific predicates, ownership, thresholds, and reporting remain
independent.

File work uses at most four native workers. Compiled-rule, parsed-file, and compact-result caches
are content-validated, process-local, and bounded. Parallel results are sorted before returning so
output remains deterministic.

## Current boundaries

- Badbox reports lexical and structural evidence, not runtime behavior or developer intent.
- There is no type resolution, macro expansion, conditional-compilation filtering, SQL query-plan
  analysis, leak proof, or transaction-atomicity proof.
- Counts describe syntax sites, not runtime execution counts or costs.
- Immediate-sibling ordering is not implemented. Ordering relations allow intervening sibling
  statements.
- Ordering by nearest callable is available only for languages with a `callable` mapping. A body
  without its own statement-list node, such as a braceless `if (flag) target();`, belongs to the
  statement that contains it.
- Only strict greater-than count aggregation is implemented.
- Syntax-error files and source files that are not UTF-8 produce diagnostics and no partial
  findings.
- Caches do not survive a CLI process and still read file contents for validation.
- Findings are bounded to 10,000 records by default. Increasing `maxFindings` adds 60 bytes per
  returned finding. `--baseline-ref` collects every finding on both sides before applying the
  limit.
- Rule format version `1` remains experimental.

## Development

Building from source requires Bun, Rust/Cargo, `cargo-nextest`, and a C compiler for Tree-sitter
grammars.

```bash
bun install
bun run build:native
bun run ci
```

`bun run ci` is the canonical full check. It runs Rust formatting, Clippy, both `cargo-nextest`
suites, the native release build, TypeScript checking, and all Bun tests.

After changing Rust, rebuild the `.node` addon before running Bun tests:

```bash
bun run build:native
bun test tests/scanner.test.ts
```

For reproducible latency, rule-scaling, and memory measurements:

```bash
bun run build:native
bun run benchmark
bun run benchmark ../zova
```

See the [benchmark methodology](benchmarks/README.md),
[optimization report](benchmarks/OPTIMIZATION.md), and
[frozen Zova corpus](tests/fixtures/zova/README.md).

### Project layout

| Path | Purpose |
| --- | --- |
| `src/cli.ts` | `check`, `test`, `create`, and `--version` commands |
| `src/reporters/` | Terminal, `--json`, and `--sarif` output |
| `src/baseline.ts` | `check --baseline-ref` git worktree comparison |
| `src/scanner/` | Public TypeScript API and native-addon loading |
| `native/src/rule_ir.rs` | Backend-independent rule model |
| `native/src/frontends/` | DSL lowering and validation |
| `native/src/backend/` | Structural backend contract and ast-grep implementation |
| `native/src/evaluator.rs` | Language-independent aggregation and findings |
| `native/tiny-dsl/` | Rust parser crate, tests, and DSL reference |
| `examples/` | Runnable rules that are never defaults |
| `tests/` | CLI, integration, packaging, corpus, and benchmark-contract tests |
| `benchmarks/` | Reproducible performance harness and reports |

## Releasing

All six npm packages and both Rust manifests must use the same release version. Validate that
invariant before publishing:

```bash
bun run scripts/validate-release.ts 0.5.0
bun run ci
```

After committing and pushing the version, run the **Release npm packages** GitHub Actions workflow
with that version. It builds and tests all five native targets, packages and smoke-tests the npm
tarballs, publishes the platform packages first, and publishes `badbox` last.

All six npm packages use npm trusted publishing through GitHub OIDC; no `NPM_TOKEN` is required.
Stable versions publish under `latest`, while prerelease versions publish under `next`.

## License

[MIT](LICENSE) © 2026 Octacity
