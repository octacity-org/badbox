import * as nodePath from "node:path";
import { pathToFileURL } from "node:url";
import packageManifest from "../../package.json" with { type: "json" };
import { iterateFindings, type CheckResult, type CheckSeverity, type RuleMetadata } from "../scanner/index.ts";
import type { Baseline } from "../baseline.ts";

const levels: Record<CheckSeverity, "note" | "warning" | "error"> = {
  info: "note", warning: "warning", error: "error",
};

/**
 * One SARIF 2.1.0 document for `badbox check --sarif`. `root` is the directory that file URIs are
 * relative to. Fingerprints are left to the consumer.
 */
export function formatSarif(result: CheckResult, root: string, baseline?: Baseline): string {
  const results = [...iterateFindings(result)].map((finding) => ({
    ruleId: finding.rule.id,
    ruleIndex: finding.ruleId,
    level: levels[finding.rule.severity],
    message: { text: escapeBraces(finding.message) },
    locations: [{
      physicalLocation: {
        artifactLocation: artifactLocation(root, finding.file),
        region: {
          startLine: finding.anchorStartLine,
          startColumn: finding.anchorStartColumn,
          endLine: finding.anchorEndLine,
          endColumn: finding.anchorEndColumn,
        },
      },
    }],
  }));
  return JSON.stringify({
    $schema: "https://json.schemastore.org/sarif-2.1.0.json",
    version: "2.1.0",
    runs: [{
      tool: {
        driver: {
          name: "badbox",
          version: packageManifest.version,
          rules: result.rules.map(reportingDescriptor),
        },
      },
      invocations: [{
        // Findings are observations. Only diagnostics make a check incomplete.
        executionSuccessful: result.diagnostics.length === 0,
        toolExecutionNotifications: result.diagnostics.map((diagnostic) => ({
          level: "error",
          message: { text: escapeBraces(diagnostic.message) },
          locations: [{ physicalLocation: { artifactLocation: artifactLocation(root, diagnostic.file) } }],
        })),
        properties: {
          checkedFiles: result.checkedFiles,
          findingCount: result.findingCount,
          suppressedCount: result.suppressedCount,
          truncated: result.truncated,
          ...(baseline ? { baseline } : {}),
        },
      }],
      originalUriBaseIds: {
        "%SRCROOT%": { description: { text: "Root of the checked repository" } },
      },
      columnKind: "unicodeCodePoints",
      results,
    }],
  }, null, 2);
}

function reportingDescriptor(rule: RuleMetadata) {
  const summary = { text: escapeBraces(rule.summary) };
  const url = documentationUrl(rule.docs);
  // Help keeps its `{{` and `}}` escapes, which SARIF shares. A rule has no single `{count}` value.
  const help = rule.help?.replaceAll(/\{\{|\}\}|\{count\}/g, (part) => part === "{count}" ? "{{count}}" : part)
    ?? summary.text;
  return {
    id: rule.id,
    shortDescription: summary,
    // GitHub code scanning requires these two; the summary stands in for missing help.
    fullDescription: summary,
    help: { text: rule.docs !== undefined && !url ? `${help}\n\nDocumentation: ${escapeBraces(rule.docs)}` : help },
    ...(url ? { helpUri: url } : {}),
    defaultConfiguration: { level: levels[rule.severity] },
  };
}

/** `docs` is free text in the DSL, while `helpUri` must be a valid URI. */
function documentationUrl(docs: string | undefined): string | undefined {
  if (docs === undefined || !/^https?:\/\//i.test(docs) || !URL.canParse(docs)) return undefined;
  return new URL(docs).href;
}

/** SARIF message strings reserve `{0}` placeholders, so literal braces are doubled. */
function escapeBraces(text: string): string {
  return text.replaceAll("{", "{{").replaceAll("}", "}}");
}

/** Files under `root` get a relative URI. Others have no repository path and stay absolute. */
export function artifactLocation(
  root: string,
  file: string,
  path: Pick<typeof nodePath, "relative" | "isAbsolute" | "sep"> = nodePath,
): { uri: string; uriBaseId?: string } {
  const segments = path.relative(root, file).split(path.sep);
  if (segments[0] === ".." || path.isAbsolute(segments.join(path.sep))) {
    return { uri: pathToFileURL(file).href };
  }
  return { uri: segments.map(encodeURIComponent).join("/"), uriBaseId: "%SRCROOT%" };
}
