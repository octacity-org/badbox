export type CheckLanguage =
  | "bash"
  | "c"
  | "cpp"
  | "csharp"
  | "css"
  | "dart"
  | "elixir"
  | "go"
  | "haskell"
  | "hcl"
  | "html"
  | "java"
  | "javascript"
  | "json"
  | "kotlin"
  | "lua"
  | "markdown"
  | "nix"
  | "php"
  | "powershell"
  | "python"
  | "ruby"
  | "rust"
  | "scala"
  | "solidity"
  | "swift"
  | "tsx"
  | "typescript"
  | "yaml"
  | "zig";
export type CheckSeverity = "info" | "warning" | "error";

export const findingRecordWidth = 15;

export const findingRecord = {
  fileId: 0,
  ruleId: 1,
  ownerStart: 2,
  ownerEnd: 3,
  observed: 4,
  startLine: 5,
  startColumn: 6,
  endLine: 7,
  endColumn: 8,
  anchorStart: 9,
  anchorEnd: 10,
  anchorStartLine: 11,
  anchorStartColumn: 12,
  anchorEndLine: 13,
  anchorEndColumn: 14,
} as const;

export interface RuleMetadata {
  readonly id: string;
  readonly language: CheckLanguage;
  readonly summary: string;
  /** Template with parameters rendered; `{count}` is the observed count, `{{`/`}}` are braces. */
  readonly message: string;
  /** Optional help template with parameters rendered; `{count}` and `{{`/`}}` behave like `message`. */
  readonly help?: string;
  /** Optional documentation URL for the rule. */
  readonly docs?: string;
  readonly severity: CheckSeverity;
  readonly threshold: number;
  readonly evidenceSubject: string;
  /**
   * Whether the rule groups by `callable or file`. A match outside every callable is then owned by
   * the whole file, from byte 0 to its end.
   */
  readonly fileFallback: boolean;
}

export interface InspectOptions {
  readonly paths: readonly string[];
  /** One or more rule files or recursively loaded rule-pack directories. */
  readonly rulePaths: readonly string[];
  /** Rule-local scalar overrides keyed as "namespace/rule.parameter". */
  readonly parameters?: Readonly<Record<string, string | number | boolean>>;
  /** Overrides each rule's strict greater-than threshold. */
  readonly threshold?: number;
  /** Include diagnostic phase timings and cache/execution counters. */
  readonly profile?: boolean;
  /** Maximum fixed-width finding records returned. Exact findingCount remains available. */
  readonly maxFindings?: number;
}

export interface PerformanceProfile {
  readonly ruleLoadMs: number;
  readonly discoveryMs: number;
  readonly readMs: number;
  readonly parseMs: number;
  readonly matchingMs: number;
  readonly ownershipMs: number;
  readonly evaluationMs: number;
  readonly aggregationMs: number;
  readonly outputBuildMs: number;
  readonly resultMergeMs: number;
  readonly serializationMs: number;
  readonly jsDecodeMs: number;
  readonly selectorExecutions: number;
  readonly ruleEvaluations: number;
  readonly ruleCacheHits: number;
  readonly ruleCacheMisses: number;
  readonly parseCacheHits: number;
  readonly parseCacheMisses: number;
  readonly resultCacheHits: number;
  readonly resultCacheMisses: number;
  readonly workerThreads: number;
}

export interface CheckResult {
  readonly recordWidth: typeof findingRecordWidth;
  readonly languages: readonly CheckLanguage[];
  readonly files: readonly string[];
  readonly rules: readonly RuleMetadata[];
  readonly checkedFiles: number;
  readonly findingCount: number;
  /** Findings above threshold that inline `badbox-ignore` comments removed; not in findingCount. */
  readonly suppressedCount: number;
  /**
   * Flat records: fileId, ruleId, ownerStart, ownerEnd, observed, startLine, startColumn, endLine,
   * endColumn, anchorStart, anchorEnd, anchorStartLine, anchorStartColumn, anchorEndLine,
   * anchorEndColumn. Offsets are UTF-8 bytes; lines and columns are 1-based, columns count Unicode
   * code points, and end columns are exclusive.
   */
  readonly findings: Uint32Array;
  readonly truncated: boolean;
  readonly diagnostics: readonly { readonly file: string; readonly message: string }[];
  readonly performance?: PerformanceProfile;
}

export interface FindingRecord {
  readonly fileId: number;
  readonly ruleId: number;
  readonly file: string;
  readonly rule: RuleMetadata;
  /** The rule message rendered for this finding. */
  readonly message: string;
  /** The rule help rendered for this finding, when declared. */
  readonly help?: string;
  readonly ownerStart: number;
  readonly ownerEnd: number;
  readonly observed: number;
  readonly startLine: number;
  readonly startColumn: number;
  readonly endLine: number;
  readonly endColumn: number;
  /** First counted match in the owner (smallest start offset, ties broken by smaller end). */
  readonly anchorStart: number;
  readonly anchorEnd: number;
  readonly anchorStartLine: number;
  readonly anchorStartColumn: number;
  readonly anchorEndLine: number;
  readonly anchorEndColumn: number;
}

export interface RuleTestOptions {
  readonly rulePaths: readonly string[];
}

/** Finding count and, for exactly one finding, its observed count. */
export interface RuleTestCounts {
  readonly findings: number;
  readonly count?: number;
}

export interface RuleTestResult {
  readonly ruleFile: string;
  readonly ruleId: string;
  readonly name: string;
  readonly input: string;
  readonly passed: boolean;
  readonly expected: RuleTestCounts;
  /** Absent when the fixture could not be checked; error explains why. */
  readonly actual?: RuleTestCounts;
  readonly error?: string;
}
