//! Tiny DSL frontend. Syntax types stop here; the engine consumes Badbox Rule IR.

use crate::{
    model::{Language, Severity},
    rule_ir::{
        Aggregation, Condition, Evidence, MessagePart, ParameterValue, Relation, RelationTarget,
        Rule, RuleTest, Scope, StructuralSelection, TextOperator, TextValue, Threshold,
    },
};
use anyhow::{Result, anyhow, bail, ensure};
use tiny_dsl::{ComparisonValue, Group, Selection, WhereClause};

pub fn compile(source: &str) -> Result<Vec<Rule>> {
    let document = tiny_dsl::parse(source)?;
    document.rules.into_iter().map(lower_rule).collect()
}

/// Lower fixture tests. `check` ignores them; only the rule test runner executes them.
pub fn tests(source: &str) -> Result<Vec<RuleTest>> {
    let tiny_dsl::Document { rules, tests, .. } = tiny_dsl::parse(source)?;
    tests
        .into_iter()
        .map(|test| {
            ensure!(
                rules.iter().any(|rule| rule.id == test.rule_id),
                "test {:?} names rule {}, which is not declared in the same file",
                test.name,
                test.rule_id
            );
            Ok(RuleTest {
                rule_id: test.rule_id,
                name: test.name,
                input: test.input,
                findings: test.expect.findings,
                count: test.expect.count,
            })
        })
        .collect()
}

fn lower_rule(rule: tiny_dsl::Rule) -> Result<Rule> {
    let language = language(&rule.language)?;
    let conditions = lower_conditions(&rule.selection, &rule.where_clauses, language, &rule.id)?;
    if conditions.iter().any(|condition| {
        matches!(condition, Condition::Relation { relation, .. } if relation.is_ordering())
    }) {
        ensure!(
            matches!(rule.group, Group::Callable | Group::CallableOrFile),
            "rule {} uses follows or precedes, which requires grouping by nearest callable",
            rule.id
        );
        ensure!(
            rule.group != Group::CallableOrFile
                || callable_kinds(language).is_none()
                || has_top_level_statements(language),
            "rule {} uses follows or precedes with \"or file\", but {} has no top-level statements",
            rule.id,
            rule.language
        );
    }
    let parameters = rule
        .parameters
        .iter()
        .map(|parameter| {
            let value = match &parameter.value {
                ComparisonValue::Integer(value) => ParameterValue::Integer(*value),
                ComparisonValue::Boolean(value) => ParameterValue::Boolean(*value),
                ComparisonValue::String(value) => ParameterValue::String(value.clone()),
                ComparisonValue::Parameter(_) => unreachable!("parser rejects parameter defaults"),
            };
            (parameter.name.clone(), value)
        })
        .collect();
    let (threshold, threshold_parameter) = match rule.condition.value {
        ComparisonValue::Integer(value) => (value, None),
        ComparisonValue::Parameter(name) => rule
            .parameters
            .iter()
            .find(|parameter| parameter.name == name)
            .and_then(|parameter| match parameter.value {
                ComparisonValue::Integer(value) => Some(value),
                _ => None,
            })
            .map(|value| (value, Some(name.clone())))
            .ok_or_else(|| anyhow!("rule {} has invalid count parameter {name}", rule.id))?,
        _ => bail!("rule {} count threshold must be an integer", rule.id),
    };
    let selection = lower_selection(&rule.selection, language)?;
    let scope = if rule.group == Group::CallableOrFile {
        Scope::NearestAncestorOrFile
    } else {
        Scope::NearestAncestor
    };
    let owners = match rule.group {
        Group::Callable | Group::CallableOrFile => callable_kinds(language)
            .ok_or_else(|| {
                anyhow!(
                    "rule {} uses callable grouping, which is not mapped for {} yet; use nearest node(...) instead",
                    rule.id,
                    rule.language
                )
            })?
            .iter()
            .map(|kind| (*kind).to_owned())
            .collect(),
        Group::Node(kinds) => kinds,
    };
    let message = message_template(&rule.report.message, "message", &rule.parameters, &rule.id)?;
    let help = rule
        .report
        .help
        .as_deref()
        .map(|text| message_template(text, "help", &rule.parameters, &rule.id))
        .transpose()?;
    Ok(Rule {
        id: rule.id,
        language,
        summary: rule.summary,
        severity: match rule.report.severity {
            tiny_dsl::Severity::Info => Severity::Info,
            tiny_dsl::Severity::Warning => Severity::Warning,
            tiny_dsl::Severity::Error => Severity::Error,
        },
        message,
        help,
        docs: rule.report.docs,
        parameters,
        threshold_parameter,
        selection,
        conditions,
        scope: scope(owners),
        aggregation: Aggregation::Count,
        threshold: Threshold::GreaterThan(threshold),
        evidence: Evidence {
            subject: rule.report.evidence,
        },
    })
}

/// Split `{count}` and `{parameter}` placeholders out of a template; `{{` and `}}` are literal braces.
fn message_template(
    message: &str,
    field: &str,
    parameters: &[tiny_dsl::Parameter],
    rule_id: &str,
) -> Result<Vec<MessagePart>> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut characters = message.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '{' if characters.next_if_eq(&'{').is_some() => text.push('{'),
            '}' if characters.next_if_eq(&'}').is_some() => text.push('}'),
            '{' => {
                let mut name = String::new();
                loop {
                    match characters.next() {
                        Some('}') => break,
                        Some(character) if character != '{' => name.push(character),
                        _ => bail!(
                            "rule {rule_id} {field} has an unclosed {{; write {{{{ for a literal brace"
                        ),
                    }
                }
                if !text.is_empty() {
                    parts.push(MessagePart::Text(std::mem::take(&mut text)));
                }
                let declared = parameters.iter().any(|parameter| parameter.name == name);
                if name == "count" {
                    ensure!(
                        !declared,
                        "rule {rule_id} {field} placeholder {{count}} is ambiguous because a \
                         parameter is also named count"
                    );
                    parts.push(MessagePart::Count);
                } else if declared {
                    parts.push(MessagePart::Parameter(name));
                } else {
                    bail!(
                        "rule {rule_id} {field} uses unknown placeholder {{{name}}}; \
                         use {{count}} or a declared parameter"
                    );
                }
            }
            '}' => {
                bail!("rule {rule_id} {field} has an unmatched }}; write }}}} for a literal brace")
            }
            character => text.push(character),
        }
    }
    if !text.is_empty() {
        parts.push(MessagePart::Text(text));
    }
    Ok(parts)
}

fn lower_selection(selection: &Selection, language: Language) -> Result<StructuralSelection> {
    Ok(match selection {
        Selection::Node(kind) => StructuralSelection::Kind(kind.clone()),
        Selection::Code {
            captures,
            template,
            selector: None,
        } => StructuralSelection::Pattern(lower_captures(template, captures, language)?),
        Selection::Code {
            captures,
            template,
            selector: Some(selector),
        } => StructuralSelection::Contextual {
            context: lower_captures(template, captures, language)?,
            selector: selector.clone(),
        },
    })
}

fn lower_conditions(
    selection: &Selection,
    clauses: &[WhereClause],
    language: Language,
    rule_id: &str,
) -> Result<Vec<Condition>> {
    let primary_captures = match selection {
        Selection::Code { captures, .. } => captures.as_slice(),
        Selection::Node(_) => &[],
    };
    let captures = match selection {
        Selection::Code { captures, .. } => captures
            .iter()
            .map(|capture| (capture.name.as_str(), capture.multiple))
            .collect::<std::collections::HashMap<_, _>>(),
        Selection::Node(_) => std::collections::HashMap::new(),
    };
    clauses
        .iter()
        .map(|clause| match clause {
            WhereClause::Text {
                capture,
                operator,
                values,
            } => {
                let multiple = captures.get(capture.as_str()).ok_or_else(|| {
                    anyhow!("rule {rule_id} filters undeclared capture {capture}")
                })?;
                ensure!(
                    !multiple,
                    "rule {rule_id} cannot apply text conditions to multiple capture {capture}"
                );
                Ok(Condition::Text {
                    capture: capture.to_ascii_uppercase(),
                    operator: match operator {
                        tiny_dsl::TextOperator::Equal => TextOperator::Equal,
                        tiny_dsl::TextOperator::NotEqual => TextOperator::NotEqual,
                        tiny_dsl::TextOperator::In => TextOperator::In,
                        tiny_dsl::TextOperator::NotIn => TextOperator::NotIn,
                        tiny_dsl::TextOperator::Matches => TextOperator::Matches,
                    },
                    values: values
                        .iter()
                        .map(|value| match value {
                            tiny_dsl::TextValue::String(value) => TextValue::Literal(value.clone()),
                            tiny_dsl::TextValue::Parameter(name) => {
                                TextValue::Parameter(name.clone())
                            }
                        })
                        .collect(),
                })
            }
            WhereClause::Relation {
                target,
                relation,
                require_all,
                across_nested_blocks,
                selections,
            } => {
                let target = match target {
                    tiny_dsl::RelationTarget::Match => RelationTarget::Match,
                    tiny_dsl::RelationTarget::Group => RelationTarget::Group,
                };
                let relation = match relation {
                    tiny_dsl::Relation::Has => Relation::Has,
                    tiny_dsl::Relation::Lacks => Relation::Lacks,
                    tiny_dsl::Relation::Inside => Relation::Inside,
                    tiny_dsl::Relation::NotInside => Relation::NotInside,
                    tiny_dsl::Relation::Follows => Relation::Follows,
                    tiny_dsl::Relation::Precedes => Relation::Precedes,
                    tiny_dsl::Relation::NotFollows => Relation::NotFollows,
                    tiny_dsl::Relation::NotPrecedes => Relation::NotPrecedes,
                };
                ensure!(
                    matches!(
                        (target, relation),
                        (
                            RelationTarget::Match,
                            Relation::Inside | Relation::NotInside
                        ) | (RelationTarget::Group, Relation::Has | Relation::Lacks)
                    ) || (target == RelationTarget::Match && relation.is_ordering()),
                    "rule {rule_id} uses a relational condition that does not execute yet"
                );
                ensure!(
                    !across_nested_blocks || relation.is_ordering(),
                    "rule {rule_id} uses \"across nested blocks\", which applies only to follows and precedes"
                );
                let shared_captures = selections
                    .iter()
                    .map(|selection| shared_capture_names(primary_captures, selection, rule_id))
                    .collect::<Result<Vec<_>>>()?;
                Ok(Condition::Relation {
                    target,
                    relation,
                    require_all: *require_all,
                    across_nested_blocks: *across_nested_blocks,
                    selections: selections
                        .iter()
                        .map(|selection| lower_selection(selection, language))
                        .collect::<Result<_>>()?,
                    shared_captures,
                })
            }
        })
        .collect()
}

fn shared_capture_names(
    primary: &[tiny_dsl::Capture],
    auxiliary: &Selection,
    rule_id: &str,
) -> Result<Vec<String>> {
    let Selection::Code {
        captures: auxiliary,
        ..
    } = auxiliary
    else {
        return Ok(Vec::new());
    };
    primary
        .iter()
        .filter_map(|primary| {
            auxiliary
                .iter()
                .find(|auxiliary| auxiliary.name == primary.name)
                .map(|auxiliary| (primary, auxiliary))
        })
        .map(|(primary, auxiliary)| {
            ensure!(
                !primary.multiple && !auxiliary.multiple,
                "rule {rule_id} cannot correlate multiple capture {}",
                primary.name
            );
            Ok(primary.name.to_ascii_uppercase())
        })
        .collect()
}

fn lower_captures(
    template: &str,
    captures: &[tiny_dsl::Capture],
    language: Language,
) -> Result<String> {
    if language == Language::PowerShell && captures.iter().any(|capture| capture.multiple) {
        bail!("PowerShell code patterns do not support multiple captures yet");
    }
    let captures = captures
        .iter()
        .map(|capture| (capture.name.as_str(), capture.multiple))
        .collect::<std::collections::HashMap<_, _>>();
    let mut output = String::with_capacity(template.len());
    let mut chars = template.char_indices().peekable();
    let mut quote = None;
    while let Some((start, character)) = chars.next() {
        if let Some(active) = quote {
            output.push(character);
            if character == '\\' {
                if let Some((_, escaped)) = chars.next() {
                    output.push(escaped);
                }
            } else if character == active {
                quote = None;
            }
            continue;
        }
        if character == '\''
            && language == Language::Rust
            && !rust_char_literal_starts(&template[start..])
        {
            // Lifetimes and loop labels are not quoted text.
            output.push(character);
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
            output.push(character);
            continue;
        }
        if character.is_ascii_alphabetic() || character == '_' {
            let mut end = start + character.len_utf8();
            while let Some(&(index, next)) = chars.peek() {
                if !next.is_ascii_alphanumeric() && next != '_' {
                    break;
                }
                chars.next();
                end = index + next.len_utf8();
            }
            let identifier = &template[start..end];
            if let Some(multiple) = captures.get(identifier) {
                let name = identifier.to_ascii_uppercase();
                if language == Language::PowerShell {
                    output.push('#');
                } else if *multiple {
                    output.push_str("$$$");
                } else {
                    output.push('$');
                }
                output.push_str(&name);
            } else {
                output.push_str(identifier);
            }
            continue;
        }
        output.push(character);
    }
    for capture in captures.keys() {
        let marker = if language == Language::PowerShell {
            format!("#{}", capture.to_ascii_uppercase())
        } else {
            format!("${}", capture.to_ascii_uppercase())
        };
        ensure!(
            output.contains(&marker),
            "declared capture {capture} is not used in the code pattern"
        );
    }
    Ok(output)
}

/// `text` starts with `'`. Rust char literals are an escape or exactly one character.
fn rust_char_literal_starts(text: &str) -> bool {
    let mut characters = text[1..].chars();
    match characters.next() {
        Some('\\') => true,
        Some(_) => characters.next() == Some('\''),
        None => false,
    }
}

fn callable_kinds(language: Language) -> Option<&'static [&'static str]> {
    match language {
        Language::Rust => Some(&["function_item", "closure_expression"]),
        Language::Go => Some(&["function_declaration", "method_declaration", "func_literal"]),
        Language::PowerShell => Some(&["function_statement"]),
        Language::Zig => Some(&["function_declaration"]),
        Language::TypeScript | Language::Tsx | Language::JavaScript => Some(&[
            "function_declaration",
            "generator_function_declaration",
            "function_expression",
            "generator_function",
            "arrow_function",
            "method_definition",
        ]),
        Language::Python => Some(&["function_definition", "lambda"]),
        Language::Java => Some(&[
            "method_declaration",
            "constructor_declaration",
            "compact_constructor_declaration",
            "lambda_expression",
        ]),
        Language::C => Some(&["function_definition"]),
        Language::Cpp => Some(&["function_definition", "lambda_expression"]),
        Language::CSharp => Some(&[
            "method_declaration",
            "constructor_declaration",
            "destructor_declaration",
            "local_function_statement",
            "lambda_expression",
            "anonymous_method_expression",
            "accessor_declaration",
            "operator_declaration",
        ]),
        Language::Php => Some(&[
            "function_definition",
            "method_declaration",
            "anonymous_function",
            "arrow_function",
        ]),
        Language::Lua => Some(&["function_declaration", "function_definition"]),
        Language::Kotlin => Some(&[
            "function_declaration",
            "anonymous_function",
            "lambda_literal",
            "secondary_constructor",
        ]),
        Language::Swift => Some(&[
            "function_declaration",
            "init_declaration",
            "deinit_declaration",
            "lambda_literal",
        ]),
        Language::Dart => Some(&[
            "function_declaration",
            "method_declaration",
            "local_function_declaration",
            "getter_declaration",
            "setter_declaration",
            "function_expression",
        ]),
        Language::Bash => Some(&["function_definition"]),
        Language::Ruby => Some(&["method", "singleton_method", "lambda", "block", "do_block"]),
        _ => None,
    }
}

/// Callable-mapped languages whose files can run statements outside every declaration.
fn has_top_level_statements(language: Language) -> bool {
    matches!(
        language,
        Language::Bash
            | Language::CSharp
            | Language::JavaScript
            | Language::Kotlin
            | Language::Lua
            | Language::Php
            | Language::PowerShell
            | Language::Python
            | Language::Ruby
            | Language::Swift
            | Language::Tsx
            | Language::TypeScript
    )
}

fn language(value: &str) -> Result<Language> {
    Ok(match value {
        "bash" => Language::Bash,
        "c" => Language::C,
        "cpp" => Language::Cpp,
        "csharp" => Language::CSharp,
        "css" => Language::Css,
        "dart" => Language::Dart,
        "elixir" => Language::Elixir,
        "go" => Language::Go,
        "haskell" => Language::Haskell,
        "hcl" => Language::Hcl,
        "html" => Language::Html,
        "java" => Language::Java,
        "javascript" => Language::JavaScript,
        "json" => Language::Json,
        "kotlin" => Language::Kotlin,
        "lua" => Language::Lua,
        "markdown" => Language::Markdown,
        "nix" => Language::Nix,
        "php" => Language::Php,
        "powershell" => Language::PowerShell,
        "python" => Language::Python,
        "ruby" => Language::Ruby,
        "rust" => Language::Rust,
        "scala" => Language::Scala,
        "solidity" => Language::Solidity,
        "swift" => Language::Swift,
        "tsx" => Language::Tsx,
        "typescript" => Language::TypeScript,
        "yaml" => Language::Yaml,
        "zig" => Language::Zig,
        _ => bail!("unsupported language {value}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_captures_lower_to_backend_metavariables() {
        let captures = [tiny_dsl::Capture {
            name: "value".to_owned(),
            multiple: false,
        }];
        assert_eq!(
            lower_captures("value.clone()", &captures, Language::Rust).unwrap(),
            "$VALUE.clone()"
        );
        assert_eq!(
            lower_captures("Invoke-Expression value", &captures, Language::PowerShell).unwrap(),
            "Invoke-Expression #VALUE"
        );
        assert_eq!(
            lower_captures("\"value\" + value", &captures, Language::Rust).unwrap(),
            "\"value\" + $VALUE"
        );
    }

    #[test]
    fn rust_lifetimes_do_not_hide_captures() {
        let captures = [tiny_dsl::Capture {
            name: "arg".to_owned(),
            multiple: false,
        }];
        assert_eq!(
            lower_captures(
                "fn a<'a>(arg: &'a str) -> &'a str { arg }",
                &captures,
                Language::Rust
            )
            .unwrap(),
            "fn a<'a>($ARG: &'a str) -> &'a str { $ARG }"
        );
        assert_eq!(
            lower_captures("f('a', '\\'', arg)", &captures, Language::Rust).unwrap(),
            "f('a', '\\'', $ARG)"
        );
        assert_eq!(
            lower_captures("'outer: loop { f(arg) }", &captures, Language::Rust).unwrap(),
            "'outer: loop { f($ARG) }"
        );
    }

    #[test]
    fn repeated_capture_names_correlate_across_all_relations_and_reject_multi_node_captures() {
        for (clause, expected_target, expected_relation) in [
            (
                "where group has any { code(handle) `handle.close()` }",
                RelationTarget::Group,
                Relation::Has,
            ),
            (
                "where group lacks any { code(handle) `handle.close()` }",
                RelationTarget::Group,
                Relation::Lacks,
            ),
            (
                "where match inside any { code(handle) `consume(handle)` }",
                RelationTarget::Match,
                Relation::Inside,
            ),
            (
                "where match not inside any { code(handle) `consume(handle)` }",
                RelationTarget::Match,
                Relation::NotInside,
            ),
        ] {
            let rules = compile(&format!(
                r#"#badbox 1
rule rust/unclosed for rust {{
  summary "unclosed"
  find code(handle) `handle.open()`
  group by nearest callable
  {clause}
  when count > 0
  report {{
    severity info
    message "handle is not closed"
    evidence "open calls"
  }}
}}
"#
            ))
            .expect("repeated single-node capture correlates in non-ordering relations");
            assert!(
                matches!(
                    rules[0].conditions.as_slice(),
                    [Condition::Relation {
                        target,
                        relation,
                        shared_captures,
                        ..
                    }] if *target == expected_target
                        && *relation == expected_relation
                        && shared_captures == &[vec!["HANDLE".to_owned()]]
                ),
                "{clause}: {:?}",
                rules[0].conditions
            );
        }

        for (primary, auxiliary) in [
            ("code(args...) `open(args)`", "code(args) `close(args)`"),
            ("code(args) `open(args)`", "code(args...) `close(args)`"),
        ] {
            let error = compile(&format!(
                r#"#badbox 1
rule rust/multi-capture for rust {{
  summary "multi"
  find {primary}
  group by nearest callable
  where group lacks any {{ {auxiliary} }}
  when count > 0
  report {{
    severity info
    message "multi"
    evidence "calls"
  }}
}}
"#
            ))
            .expect_err("multi-node captures cannot be correlated");
            assert!(
                error
                    .to_string()
                    .contains("cannot correlate multiple capture args"),
                "{error}"
            );
        }
    }

    #[test]
    fn negated_containment_applies_only_to_matches() {
        let rule = |clause: &str| {
            format!(
                r#"#badbox 1
rule rust/outside for rust {{
  summary "outside"
  find code(value) `value.unwrap()`
  group by nearest callable
  {clause}
  when count > 0
  report {{
    severity info
    message "outside"
    evidence "unwrap calls"
  }}
}}
"#
            )
        };
        let rules = compile(&rule("where match not inside any { node loop_expression }"))
            .expect("match not inside lowers");
        assert!(matches!(
            rules[0].conditions[0],
            Condition::Relation {
                target: RelationTarget::Match,
                relation: Relation::NotInside,
                ..
            }
        ));
        let error = compile(&rule("where group not inside any { node loop_expression }"))
            .expect_err("group containment is not executable");
        assert!(
            error.to_string().contains("does not execute yet"),
            "{error}"
        );
    }

    #[test]
    fn selected_code_lowers_to_a_contextual_pattern() {
        let rules = compile(
            r#"#badbox 1
rule c/free-calls for c {
  summary "free calls"
  find code(pointer) `void f() { free(pointer); }` select call_expression
  group by nearest node(function_definition)
  when count > 0
  report {
    severity info
    message "free calls"
    evidence "free calls"
  }
}
"#,
        )
        .expect("contextual pattern lowers");
        assert_eq!(
            rules[0].selection,
            StructuralSelection::Contextual {
                context: "void f() { free($POINTER); }".to_owned(),
                selector: "call_expression".to_owned(),
            }
        );
    }

    #[test]
    fn ordering_relations_lower_for_callable_groups() {
        let rules = compile(
            r#"#badbox 1
rule rust/guarded for rust {
  summary "guarded"
  find code(value) `value.clone()`
  group by nearest callable
  where match follows any { node return_expression }
  when count > 0
  report {
    severity info
    message "guard missing"
    evidence "clone call sites"
  }
}
"#,
        )
        .expect("follows lowers into rule IR");
        assert!(matches!(
            rules[0].conditions.as_slice(),
            [Condition::Relation {
                target: RelationTarget::Match,
                relation: Relation::Follows,
                require_all: false,
                ..
            }]
        ));
    }

    #[test]
    fn messages_lower_count_and_parameter_placeholders() {
        let rule = |parameters: &str, message: &str| {
            format!(
                r#"#badbox 1
rule rust/messages for rust {{
  summary "messages"
  {parameters}
  find code(value) `value.clone()`
  group by nearest callable
  when count > 0
  report {{
    severity info
    message "{message}"
    evidence "clone calls"
  }}
}}
"#
            )
        };
        let rules = compile(&rule(
            "param limit = 2",
            "{count} clones, limit {limit}, braces {{x}}",
        ))
        .expect("placeholders lower");
        assert_eq!(
            rules[0].message,
            [
                MessagePart::Count,
                MessagePart::Text(" clones, limit ".to_owned()),
                MessagePart::Parameter("limit".to_owned()),
                MessagePart::Text(", braces {x}".to_owned()),
            ]
        );
        for (parameters, message, expected) in [
            ("", "{limit}", "unknown placeholder {limit}"),
            ("", "open {count", "unclosed {"),
            ("", "close }", "unmatched }"),
            ("param count = 1", "{count}", "ambiguous"),
        ] {
            let error = compile(&rule(parameters, message)).expect_err(message);
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn report_help_and_docs_lower_into_rule_ir_with_message_validation() {
        let rule = |parameters: &str, report_extra: &str| {
            format!(
                r#"#badbox 1
rule rust/help-docs for rust {{
  summary "help and docs"
  {parameters}
  find code(value) `value.clone()`
  group by nearest callable
  when count > 0
  report {{
    severity info
    message "clones"
    evidence "clone calls"
    {report_extra}
  }}
}}
"#
            )
        };

        let minimal = compile(&rule("", "")).expect("minimal rule lowers");
        assert_eq!(minimal[0].help, None);
        assert_eq!(minimal[0].docs, None);

        let full = compile(&rule(
            "param limit = 2",
            r#"help "Keep clones <= {limit} (found {count}), literal {{braces}}"
    docs "https://example.org/rules/rust/clones""#,
        ))
        .expect("help and docs lower");
        assert_eq!(
            full[0].help.as_deref(),
            Some(
                [
                    MessagePart::Text("Keep clones <= ".to_owned()),
                    MessagePart::Parameter("limit".to_owned()),
                    MessagePart::Text(" (found ".to_owned()),
                    MessagePart::Count,
                    MessagePart::Text("), literal {braces}".to_owned()),
                ]
                .as_slice()
            )
        );
        assert_eq!(
            full[0].docs.as_deref(),
            Some("https://example.org/rules/rust/clones")
        );

        for (parameters, help, expected) in [
            ("", "{limit}", "unknown placeholder {limit}"),
            ("", "open {count", "unclosed {"),
            ("", "close }", "unmatched }"),
            ("param count = 1", "{count}", "ambiguous"),
        ] {
            let error = compile(&rule(parameters, &format!(r#"help "{help}""#))).expect_err(help);
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn negated_ordering_relations_lower_for_callable_groups() {
        for (text, expected) in [
            ("not follows", Relation::NotFollows),
            ("not precedes", Relation::NotPrecedes),
        ] {
            let rules = compile(&format!(
                r#"#badbox 1
rule rust/unreleased for rust {{
  summary "unreleased"
  find code(value) `value.lock()`
  group by nearest callable
  where match {text} all {{ code(value) `drop(value)` }}
  when count > 0
  report {{
    severity info
    message "unreleased"
    evidence "lock calls"
  }}
}}
"#
            ))
            .expect("negated ordering lowers into rule IR");
            assert!(matches!(
                rules[0].conditions.as_slice(),
                [Condition::Relation {
                    target: RelationTarget::Match,
                    relation,
                    require_all: true,
                    shared_captures,
                    ..
                }] if *relation == expected && shared_captures == &[vec!["VALUE".to_owned()]]
            ));
        }
    }

    #[test]
    fn ordering_relations_require_callable_groups() {
        let error = compile(
            r#"#badbox 1
rule rust/guarded for rust {
  summary "guarded"
  find code(value) `value.clone()`
  group by nearest node(function_item)
  where match follows any { node return_expression }
  when count > 0
  report {
    severity info
    message "guard missing"
    evidence "clone call sites"
  }
}
"#,
        )
        .expect_err("ordering requires a callable boundary");
        assert!(error.to_string().contains("grouping by nearest callable"));
    }

    fn ordering_rule(language: &str, group: &str, clause: &str) -> String {
        format!(
            r#"#badbox 1
rule {language}/x for {language} {{
  summary "x"
  find code() `target()`
  group by nearest {group}
  where {clause} {{ code() `prepare()` }}
  when count > 0
  report {{
    severity info
    message "x"
    evidence "x"
  }}
}}
"#
        )
    }

    #[test]
    fn callable_or_file_lowers_to_a_file_fallback_scope() {
        for language in ["python", "rust"] {
            let rules = compile(&ordering_rule(
                language,
                "callable or file",
                "group lacks any",
            ))
            .expect("group evidence works for every callable language");
            assert!(rules[0].scope.falls_back_to_file());
        }
        let rules = compile(&ordering_rule("python", "callable", "match follows any"))
            .expect("callable grouping lowers");
        assert!(!rules[0].scope.falls_back_to_file());
    }

    #[test]
    fn callable_or_file_orders_only_languages_with_top_level_statements() {
        for language in ["go", "rust", "c", "cpp", "zig", "java", "dart"] {
            for clause in ["match follows any", "match not precedes any"] {
                let error = compile(&ordering_rule(language, "callable or file", clause))
                    .expect_err(language);
                assert_eq!(
                    error.to_string(),
                    format!(
                        "rule {language}/x uses follows or precedes with \"or file\", but {language} has no top-level statements"
                    )
                );
            }
        }
        let error = compile(&ordering_rule(
            "scala",
            "callable or file",
            "match follows any",
        ))
        .expect_err("scala has no callable mapping");
        assert!(error.to_string().contains("not mapped for scala"));
    }

    #[test]
    fn nested_blocks_modifier_applies_only_to_ordering() {
        let rules = compile(&ordering_rule(
            "python",
            "callable",
            "match not follows all across nested blocks",
        ))
        .expect("nested ordering lowers");
        assert!(matches!(
            rules[0].conditions.as_slice(),
            [Condition::Relation {
                relation: Relation::NotFollows,
                across_nested_blocks: true,
                ..
            }]
        ));
        for clause in [
            "group has any",
            "group lacks any",
            "match inside any",
            "match not inside any",
        ] {
            let error = compile(&ordering_rule(
                "python",
                "callable",
                &format!("{clause} across nested blocks"),
            ))
            .expect_err(clause);
            assert!(
                error
                    .to_string()
                    .contains("applies only to follows and precedes"),
                "{error}"
            );
        }
    }

    #[test]
    fn repeated_ordering_capture_names_lower_as_equality_joins() {
        let rules = compile(
            r#"#badbox 1
rule zig/correlated for zig {
  summary "correlated"
  find code(statement) `statement.clearBindings()`
  group by nearest callable
  where match follows any { code(statement) `statement.reset()` }
  when count > 0
  report {
    severity info
    message "same statement"
    evidence "statement sites"
  }
}
"#,
        )
        .expect("shared captures lower into rule IR");
        assert!(matches!(
            rules[0].conditions.as_slice(),
            [Condition::Relation {
                shared_captures,
                ..
            }] if shared_captures == &[vec!["STATEMENT".to_owned()]]
        ));
    }
}
