import { expect, test } from "bun:test";
import { posix, win32 } from "node:path";
import packageManifest from "../package.json" with { type: "json" };
import { artifactLocation, formatSarif } from "../src/reporters/sarif.ts";
import type { CheckResult, RuleMetadata } from "../src/scanner/index.ts";

const rule = (overrides: Partial<RuleMetadata>): RuleMetadata => ({
  id: "rust/probe",
  language: "rust",
  summary: "Probe {summary}",
  message: "{count} calls in {{braces}}",
  severity: "warning",
  threshold: 1,
  evidenceSubject: "calls",
  fileFallback: false,
  ...overrides,
});

const check = (overrides: Partial<CheckResult> = {}): CheckResult => ({
  recordWidth: 15,
  languages: ["rust"],
  files: ["/repo/src/a b.rs"],
  rules: [
    rule({ id: "rust/info", severity: "info", help: "Found {count}, literal {{x}}.", docs: "https://example.org/a b" }),
    rule({ id: "rust/warning", docs: "docs/{rules}.md" }),
    rule({ id: "rust/error", severity: "error" }),
  ],
  checkedFiles: 1,
  findingCount: 3,
  suppressedCount: 4,
  findings: new Uint32Array([0, 1, 2].flatMap((ruleId) => [0, ruleId, 0, 90, 2, 1, 1, 9, 2, 20, 30, 3, 5, 4, 7])),
  truncated: false,
  diagnostics: [],
  ...overrides,
});

test("maps findings, rules, and counts to one SARIF run", () => {
  const text = formatSarif(check(), "/repo");
  expect(formatSarif(check(), "/repo")).toBe(text);
  const document = JSON.parse(text);
  expect(document.version).toBe("2.1.0");
  expect(document.runs).toHaveLength(1);
  const [run] = document.runs;
  expect(run.columnKind).toBe("unicodeCodePoints");
  expect(run.tool.driver).toMatchObject({ name: "badbox", version: packageManifest.version });
  const summary = { text: "Probe {{summary}}" };
  expect(run.tool.driver.rules).toEqual([
    {
      id: "rust/info", shortDescription: summary, fullDescription: summary,
      help: { text: "Found {{count}}, literal {{x}}." }, helpUri: "https://example.org/a%20b",
      defaultConfiguration: { level: "note" },
    },
    {
      id: "rust/warning", shortDescription: summary, fullDescription: summary,
      help: { text: "Probe {{summary}}\n\nDocumentation: docs/{{rules}}.md" },
      defaultConfiguration: { level: "warning" },
    },
    {
      id: "rust/error", shortDescription: summary, fullDescription: summary, help: summary,
      defaultConfiguration: { level: "error" },
    },
  ]);
  expect(run.results.map((result: { ruleId: string; ruleIndex: number; level: string }) =>
    [result.ruleId, result.ruleIndex, result.level])).toEqual([
    ["rust/info", 0, "note"], ["rust/warning", 1, "warning"], ["rust/error", 2, "error"],
  ]);
  expect(run.results[0]).toMatchObject({
    message: { text: "2 calls in {{braces}}" },
    locations: [{
      physicalLocation: {
        artifactLocation: { uri: "src/a%20b.rs", uriBaseId: "%SRCROOT%" },
        region: { startLine: 3, startColumn: 5, endLine: 4, endColumn: 7 },
      },
    }],
  });
  expect(run.invocations).toEqual([{
    executionSuccessful: true,
    toolExecutionNotifications: [],
    properties: { checkedFiles: 1, findingCount: 3, suppressedCount: 4, truncated: false },
  }]);
});

test("reports diagnostics as error notifications and records the baseline", () => {
  const document = JSON.parse(formatSarif(check({
    findings: new Uint32Array(), findingCount: 0,
    diagnostics: [{ file: "/repo/src/bad.rs", message: "syntax {error}" }],
  }), "/repo", { ref: "main", hiddenCount: 2 }));
  expect(document.runs[0].results).toEqual([]);
  expect(document.runs[0].invocations[0]).toMatchObject({
    executionSuccessful: false,
    toolExecutionNotifications: [{
      level: "error",
      message: { text: "syntax {{error}}" },
      locations: [{ physicalLocation: { artifactLocation: { uri: "src/bad.rs", uriBaseId: "%SRCROOT%" } } }],
    }],
    properties: { baseline: { ref: "main", hiddenCount: 2 } },
  });
});

test("file URIs are relative, percent-encoded, and use forward slashes on Windows", () => {
  const relative = (uri: string) => ({ uri, uriBaseId: "%SRCROOT%" });
  expect(artifactLocation("C:\\repo", "C:\\repo\\src\\ü #1.rs", win32)).toEqual(relative("src/%C3%BC%20%231.rs"));
  expect(artifactLocation("\\\\host\\share\\repo", "\\\\host\\share\\repo\\a.rs", win32)).toEqual(relative("a.rs"));
  expect(artifactLocation("/repo", "/repo/..odd/a\\b.rs", posix)).toEqual(relative("..odd/a%5Cb.rs"));
  for (const location of [
    artifactLocation("C:\\repo", "D:\\other\\a.rs", win32),
    artifactLocation("/repo", "/repository/a.rs", posix),
  ]) {
    expect(location.uri).toStartWith("file:///");
    expect(location.uriBaseId).toBeUndefined();
  }
});
