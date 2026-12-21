import { afterAll, describe, expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { inspect, iterateFindings } from "../src/scanner/index.ts";

const temporaryRoots: string[] = [];

afterAll(async () => {
  await Promise.all(temporaryRoots.map((root) => rm(root, { recursive: true, force: true })));
});

interface Probe {
  readonly clause?: string;
  readonly group?: string;
  readonly name?: string;
  readonly target?: string;
}

const rule = (language: string, { clause = "", group = "callable or file", name = "probe", target }: Probe) =>
  `rule ${language}/${name} for ${language} {
  summary "probe"
  find ${target ?? call(language, "target")}
  group by nearest ${group}
  ${clause}
  when count > 0
  report {
    severity info
    message "probe"
    evidence "probe sites"
  }
}
`;

/** Bash and PowerShell commands have no parentheses; PHP and C# only parse a call as a statement. */
function call(language: string, name: string): string {
  if (language === "bash" || language === "powershell") return `code() \`${name}\``;
  if (language === "csharp") return `code() \`class C { void M() { ${name}(); } }\` select invocation_expression`;
  return `code() \`${name}()\``;
}

const relation = (language: string, text: string, name = "prepare") => `where match ${text} { ${call(language, name)} }`;

async function check(extension: string, source: string, ...rules: string[]) {
  const root = await mkdtemp(join(tmpdir(), "badbox-file-groups-"));
  temporaryRoots.push(root);
  const path = join(root, `input.${extension}`);
  const rulePath = join(root, "rules.badbox");
  await Bun.write(path, source);
  await Bun.write(rulePath, `#badbox 1\n${rules.join("\n")}`);
  const result = await inspect({ paths: [path], rulePaths: [rulePath] });
  expect(result.diagnostics).toEqual([]);
  const bytes = new TextEncoder().encode(source);
  return {
    result,
    findings: [...iterateFindings(result)].map((finding) => ({
      rule: finding.rule.id.split("/")[1]!,
      owner: finding.ownerStart === 0 && finding.ownerEnd === bytes.length
        ? "file"
        : new TextDecoder().decode(bytes.slice(finding.ownerStart, finding.ownerEnd)),
      observed: finding.observed,
      anchorLine: finding.anchorStartLine,
    })),
  };
}

/** Lines of the first counted match per owner, for sources with one target per owner. */
const lines = async (extension: string, source: string, ...rules: string[]) =>
  (await check(extension, source, ...rules)).findings.map((finding) => finding.anchorLine);

describe("group by nearest callable or file", () => {
  // `inside` holds the same calls in a callable, so every language proves both owners.
  const languages = [
    { language: "python", extension: "py", top: "prepare()\ntarget()\n", inside: "def f():\n    target()\n" },
    { language: "javascript", extension: "js", top: "prepare();\ntarget();\n", inside: "function f() { target(); }\n" },
    { language: "typescript", extension: "ts", top: "prepare();\ntarget();\n", inside: "function f() { target(); }\n" },
    { language: "tsx", extension: "tsx", top: "prepare();\ntarget();\n", inside: "function f() { target(); }\n" },
    { language: "bash", extension: "sh", top: "prepare\ntarget\n", inside: "f() { target; }\n" },
    { language: "ruby", extension: "rb", top: "prepare()\ntarget()\n", inside: "def f\n  target()\nend\n" },
    { language: "lua", extension: "lua", top: "prepare()\ntarget()\n", inside: "function f() target() end\n" },
    { language: "php", extension: "php", top: "<?php\nprepare();\ntarget();\n", inside: "function f() { target(); }\n" },
    { language: "powershell", extension: "ps1", top: "prepare\ntarget\n", inside: "function f { target }\n" },
    { language: "csharp", extension: "cs", top: "prepare();\ntarget();\n", inside: "class C { void F() { target(); } }\n" },
    { language: "kotlin", extension: "kts", top: "prepare()\ntarget()\n", inside: "fun f() { target() }\n" },
    { language: "swift", extension: "swift", top: "prepare()\ntarget()\n", inside: "func f() { target() }\n" },
  ];

  test("orders top-level statements in every language that has them", async () => {
    for (const { language, extension, top, inside } of languages) {
      const reversed = top.replace("prepare", "_").replace("target", "prepare").replace("_", "target");
      const targetLine = top.split("\n").findIndex((line) => line.startsWith("target")) + 1;
      const matched = async (text: string, source: string) =>
        [language, text, await lines(extension, source, rule(language, { clause: relation(language, text) }))];
      expect(await matched("follows any", top)).toEqual([language, "follows any", [targetLine]]);
      expect(await matched("not follows any", top)).toEqual([language, "not follows any", []]);
      expect(await matched("precedes any", top)).toEqual([language, "precedes any", []]);
      expect(await matched("not precedes any", top)).toEqual([language, "not precedes any", [targetLine]]);
      expect(await matched("precedes any", reversed)).toEqual([language, "precedes any", [targetLine - 1]]);
      expect(await matched("not precedes any", reversed)).toEqual([language, "not precedes any", []]);

      const { findings } = await check(extension, top + inside, rule(language, {}));
      expect([language, findings.length, findings[0]?.owner]).toEqual([language, 2, "file"]);
      expect(findings[1]!.owner).not.toBe("file");
    }
  });

  test("top-level and callable matches never order against each other", async () => {
    const cases = [
      ["python", "py", "prepare()\ndef f():\n    target()\n", "def f():\n    prepare()\ntarget()\n"],
      ["javascript", "js", "prepare();\nfunction f() { target(); }\n", "function f() { prepare(); }\ntarget();\n"],
      ["bash", "sh", "prepare\nf() { target; }\n", "f() { prepare; }\ntarget\n"],
    ] as const;
    for (const [language, extension, ...sources] of cases) {
      for (const source of sources) {
        for (const modifier of ["", " across nested blocks"]) {
          const follows = rule(language, { clause: relation(language, `follows any${modifier}`) });
          expect([source, await lines(extension, source, follows)]).toEqual([source, []]);
        }
      }
    }
  });

  test("counts and group evidence cover the file in languages without top-level statements", async () => {
    const source = "static A: u8 = target();\nstatic B: u8 = target();\nfn f() { target(); }\n";
    const counted = await check("rs", source, rule("rust", {}));
    expect(counted.findings).toEqual([
      { rule: "probe", owner: "file", observed: 2, anchorLine: 1 },
      { rule: "probe", owner: "fn f() { target(); }", observed: 1, anchorLine: 3 },
    ]);
    const evidence = (text: string) => rule("rust", { clause: `where group ${text} any { node static_item }` });
    expect(await lines("rs", source, evidence("has"))).toEqual([1]);
    expect(await lines("rs", source, evidence("lacks"))).toEqual([3]);
    const inside = rule("rust", { clause: "where match inside any { node static_item }" });
    expect((await check("rs", source, inside)).findings).toEqual([
      { rule: "probe", owner: "file", observed: 2, anchorLine: 1 },
    ]);
  });

  test("the owner spans the whole file, including leading blank lines and comments", async () => {
    const { result } = await check("py", "\n\n# note\ntarget()\n\n", rule("python", {}));
    expect([...iterateFindings(result)][0]).toMatchObject({
      ownerStart: 0, ownerEnd: 19, startLine: 1, startColumn: 1, anchorStartLine: 4,
    });
    expect(result.rules[0]!.fileFallback).toBe(true);
  });

  test("callable and callable-or-file rules with the same selector stay separate", async () => {
    const source = "prepare()\ntarget()\ndef f():\n    prepare()\n    target()\n";
    const clause = relation("python", "follows any");
    const { findings } = await check("py", source,
      rule("python", { name: "callable-only", group: "callable", clause }),
      rule("python", { name: "with-file", clause }));
    expect(findings.map((finding) => [finding.rule, finding.owner === "file", finding.anchorLine])).toEqual([
      ["with-file", true, 2],
      ["callable-only", false, 5],
      ["with-file", false, 5],
    ]);
  });

  test("nearest callable ignores top-level code and keeps lambda and default-argument results", async () => {
    const source = "prepare()\ntarget()\n" +
      "pair = lambda: (prepare(), target())\n" +
      "def f(a=prepare(), b=target()):\n    pass\n" +
      "def g(a=prepare()):\n    target()\n";
    for (const group of ["callable", "callable or file"]) {
      const top = group === "callable" ? [] : [2];
      for (const modifier of ["", " across nested blocks"]) {
        const matched = (text: string) => lines("py", source,
          rule("python", { group, clause: relation("python", `${text} any${modifier}`) }));
        expect([group, modifier, await matched("follows")]).toEqual([group, modifier, top]);
        expect([group, modifier, await matched("not follows")]).toEqual([group, modifier, [3, 4, 7]]);
      }
    }
  });

  test("badbox-ignore above the anchor suppresses file and callable findings", async () => {
    const source = "import x\n# badbox-ignore python/probe\ntarget()\n" +
      "def f():\n    # badbox-ignore python/probe\n    target()\n" +
      "def g():\n    # badbox-ignore python/other\n    target()\n";
    const { result, findings } = await check("py", source, rule("python", {}));
    expect(result.suppressedCount).toBe(2);
    expect(findings.map((finding) => finding.anchorLine)).toEqual([9]);
  });
});

describe("ordering across nested blocks", () => {
  const python = async (source: string, text: string) =>
    await lines("py", source, rule("python", { group: "callable", clause: relation("python", text) }));
  const wrap = (block: string, call: string) => `    ${block}:\n        ${call}\n` +
    (block === "try" ? "    finally:\n        pass\n" : "");
  const blocks = ["if flag", "with ctx", "for x in xs", "while flag", "try"];

  test("orders a statement against an enclosing block in both directions", async () => {
    for (const block of blocks) {
      const deepTarget = `def f():\n    prepare()\n${wrap(block, "target()")}`;
      const deepRelated = `def f():\n${wrap(block, "prepare()")}    target()\n`;
      const deepTargetFirst = `def f():\n${wrap(block, "target()")}    prepare()\n`;
      const deepRelatedLast = `def f():\n    target()\n${wrap(block, "prepare()")}`;
      for (const [source, text, line] of [
        [deepTarget, "follows any", 4],
        [deepRelated, "follows any", block === "try" ? 6 : 4],
        [deepTargetFirst, "precedes any", 3],
        [deepRelatedLast, "precedes any", 2],
      ] as const) {
        const outcome = [
          source,
          await python(source, text),
          await python(source, `${text} across nested blocks`),
          await python(source, `not ${text} across nested blocks`),
        ];
        expect(outcome).toEqual([source, [], [line], []]);
      }
      for (const [source, text] of [[deepTarget, "precedes any"], [deepRelated, "precedes any"],
        [deepTargetFirst, "follows any"], [deepRelatedLast, "follows any"]] as const) {
        expect([source, await python(source, `${text} across nested blocks`)]).toEqual([source, []]);
      }
    }
  });

  test("keeps same-block ordering and lifts through several levels", async () => {
    expect(await python("def f():\n    prepare()\n    target()\n", "follows any across nested blocks")).toEqual([3]);
    const deep = "def f():\n    prepare()\n    if a:\n        for x in xs:\n            with c:\n                target()\n";
    expect(await python(deep, "follows any across nested blocks")).toEqual([6]);
  });

  test("sibling blocks and headers of the same statement never order", async () => {
    for (const source of [
      "def f():\n    if a:\n        prepare()\n    else:\n        target()\n",
      "def f():\n    if a:\n        target()\n    else:\n        prepare()\n",
      "def f():\n    if a:\n        if b:\n            prepare()\n    elif c:\n        target()\n",
      "def f():\n    try:\n        prepare()\n    except E:\n        target()\n",
      "def f():\n    if a:\n        prepare()\n    if b:\n        target()\n",
      "def f():\n    if prepare():\n        target()\n",
    ]) {
      const targetLine = source.split("\n").findIndex((line) => line.includes("target()")) + 1;
      for (const text of ["follows", "precedes"]) {
        const outcome = [
          source,
          await python(source, `${text} any across nested blocks`),
          await python(source, `not ${text} any across nested blocks`),
        ];
        expect(outcome).toEqual([source, [], [targetLine]]);
      }
    }
  });

  test("a nested callable stays a boundary", async () => {
    for (const source of [
      "def f():\n    prepare()\n    if a:\n        def g():\n            target()\n",
      "def f():\n    def g():\n        prepare()\n    if a:\n        target()\n",
    ]) {
      expect(await python(source, "follows any across nested blocks")).toEqual([]);
    }
  });

  test("combines with captures, all, and a same-block condition in one rule", async () => {
    const source = "def f():\n    a.open()\n    if x:\n        a.use()\n        b.use()\n";
    const correlated = (condition: string) => rule("python", {
      group: "callable", target: "code(handle) `handle.use()`",
      clause: `where match ${condition} { code(handle) \`handle.open()\` }`,
    });
    expect(await lines("py", source, correlated("follows any across nested blocks"))).toEqual([4]);
    expect(await lines("py", source, correlated("not follows any across nested blocks"))).toEqual([5]);
    const mixed = correlated("follows all across nested blocks").replace("  when count",
      "  where match precedes any { code() `b.use()` }\n  when count");
    expect(await lines("py", source, mixed)).toEqual([4]);
    const mixedSameBlock = correlated("follows all across nested blocks").replace("  when count",
      "  where match follows any { code() `a.open()` }\n  when count");
    expect(await lines("py", source, mixedSameBlock)).toEqual([]);
  });

  test("works at top level with callable or file", async () => {
    const cases = [
      ["python", "py", "prepare()\nif __name__ == \"__main__\":\n    target()\n", 3],
      ["javascript", "js", "prepare();\nif (flag) {\n  target();\n}\n", 3],
      ["bash", "sh", "prepare\nfor x in y; do\n  target\ndone\n", 3],
    ] as const;
    for (const [language, extension, source, line] of cases) {
      const matched = (text: string) => lines(extension, source, rule(language, { clause: relation(language, text) }));
      expect([language, await matched("follows any")]).toEqual([language, []]);
      expect([language, await matched("follows any across nested blocks")]).toEqual([language, [line]]);
    }
  });

  test("lifts through if blocks and separates branches in other languages", async () => {
    const cases = [
      ["rust", "rs", "fn f() { prepare(); if a { target(); } }", "fn f() { if a { prepare(); } else { target(); } }"],
      ["go", "go", "package p\nfunc f() { prepare(); if a { target() } }",
        "package p\nfunc f() { if a { prepare() } else { target() } }"],
      ["typescript", "ts", "function f() { prepare(); if (a) { target(); } }",
        "function f() { if (a) { prepare(); } else { target(); } }"],
      ["java", "java", "class C { void f() { prepare(); if (a) { target(); } } }",
        "class C { void f() { if (a) { prepare(); } else { target(); } } }"],
      ["kotlin", "kt", "fun f() { prepare()\n if (a) { target() } }",
        "fun f() { if (a) { prepare() } else { target() } }"],
      ["swift", "swift", "func f() { prepare()\n if a { target() } }",
        "func f() { if a { prepare() } else { target() } }"],
      ["ruby", "rb", "def f\n  prepare()\n  if a\n    target()\n  end\nend",
        "def f\n  if a\n    prepare()\n  else\n    target()\n  end\nend"],
      ["lua", "lua", "function f() prepare() if a then target() end end",
        "function f() if a then prepare() else target() end end"],
      ["php", "php", "<?php function f() { prepare(); if ($a) { target(); } }",
        "<?php function f() { if ($a) { prepare(); } else { target(); } }"],
      ["powershell", "ps1", "function f { prepare; if ($a) { target } }",
        "function f { if ($a) { prepare } else { target } }"],
    ] as const;
    for (const [language, extension, nested, branches] of cases) {
      const matched = async (source: string) => (await lines(extension, source, rule(language, {
        group: "callable", clause: relation(language, "follows any across nested blocks"),
      }))).length;
      expect([language, await matched(nested), await matched(branches)]).toEqual([language, 1, 0]);
    }
  });
});
