//! ast-grep implementation. No ast-grep AST types cross this module boundary.

use super::{Selection, SelectionTimings, StructuralBackend};
use crate::{
    model::{ByteRange, Language, OwnedMatch, RawOwner},
    rule_ir::{
        Condition, ParameterValue, Relation, RelationTarget, Rule, StructuralSelection,
        TextOperator, TextValue,
    },
};
use anyhow::{Context, Result, bail, ensure};
use ast_grep_core::{
    AstGrep, Matcher, Node, Pattern,
    language::Language as AstGrepLanguage,
    matcher::{KindMatcher, MatcherExt, NodeMatch, PatternBuilder, PatternError},
    meta_var::MetaVariable,
    tree_sitter::{LanguageExt, StrDoc, TSLanguage, TSRange},
};
use ast_grep_language::SupportLang;
use regex::Regex;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

pub struct AstGrepBackend;

enum CompiledSelector {
    Pattern(Box<Pattern>),
    Kind(KindMatcher),
}

struct CompiledStructuralSelector {
    selection: StructuralSelection,
    matcher: CompiledSelector,
    potential_kinds: Option<Vec<usize>>,
}

enum CompiledTextMatcher {
    Equal(String),
    NotEqual(String),
    In(Vec<String>),
    NotIn(Vec<String>),
    Regex(Regex),
}

struct CompiledTextCondition {
    capture: String,
    matcher: CompiledTextMatcher,
}

struct CompiledRelationCondition {
    target: RelationTarget,
    relation: Relation,
    require_all: bool,
    across_nested_blocks: bool,
    selectors: Vec<Arc<CompiledStructuralSelector>>,
    shared_captures: Vec<Vec<String>>,
}

pub struct FinderPlan {
    selectors: Vec<Arc<CompiledStructuralSelector>>,
    primary_uses: Vec<Vec<usize>>,
    relation_selectors: Vec<Vec<Vec<usize>>>,
    ordering_uses: Vec<Vec<RelationUse>>,
    correlated_range_uses: Vec<Vec<RelationUse>>,
    rules_need_sequence: Vec<bool>,
    rules_need_correlation: Vec<bool>,
    needs_ranges: Vec<bool>,
    by_kind: HashMap<usize, Vec<usize>>,
    any_kind: Vec<usize>,
}

#[derive(Clone, Copy)]
struct RelationUse {
    rule_index: usize,
    relation_index: usize,
    selection_index: usize,
}

#[derive(Clone, Copy)]
struct RangeFact {
    range: ByteRange,
    kind: u16,
    correlation_id: u32,
}

#[derive(Hash, PartialEq, Eq)]
enum GroupCorrelationKey {
    None,
    Single(Option<u32>),
    Many(Vec<Option<u32>>),
}

#[derive(Clone, Copy)]
struct SequenceContext {
    statement: ByteRange,
    block: ByteRange,
}

/// Statement lists around a match, from the inside out.
#[derive(Clone)]
struct Sequence {
    nearest: SequenceContext,
    /// Further lists up to the owner. Collected only for `across nested blocks`.
    enclosing: Vec<SequenceContext>,
}

#[derive(Clone)]
struct OrderingFact {
    owner: RawOwner,
    sequence: Sequence,
    correlation_id: Option<u32>,
}

struct CandidateMatch {
    matched: OwnedMatch,
    kind: u16,
    sequence: Option<Sequence>,
    correlation_ids: Vec<Option<u32>>,
}

#[derive(Default)]
struct CaptureInterner {
    values: HashMap<String, u32>,
    tuples: HashMap<Vec<u32>, u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExecutionKey {
    language: Language,
    selector: StructuralSelection,
    conditions: Vec<Condition>,
    owners: Vec<String>,
    file_fallback: bool,
}

pub struct CompiledRule {
    rule: Rule,
    selector: Arc<CompiledStructuralSelector>,
    owners: Vec<KindMatcher>,
    file_fallback: bool,
    across_nested_blocks: bool,
    text_conditions: Vec<CompiledTextCondition>,
    relations: Vec<CompiledRelationCondition>,
    relation_capture_offsets: Vec<usize>,
    execution_key: ExecutionKey,
}

pub struct ParsedFile(AstGrep<StrDoc<BackendLanguage>>);

#[derive(Clone, Copy, Debug)]
enum BackendLanguage {
    BuiltIn(SupportLang),
    PowerShell,
    Zig,
}

impl AstGrepLanguage for BackendLanguage {
    fn kind_to_id(&self, kind: &str) -> u16 {
        match self {
            Self::BuiltIn(language) => language.kind_to_id(kind),
            Self::PowerShell | Self::Zig => self.get_ts_language().id_for_node_kind(kind, true),
        }
    }

    fn field_to_id(&self, field: &str) -> Option<u16> {
        match self {
            Self::BuiltIn(language) => language.field_to_id(field),
            Self::PowerShell | Self::Zig => self
                .get_ts_language()
                .field_id_for_name(field)
                .map(|id| id.get()),
        }
    }

    fn meta_var_char(&self) -> char {
        match self {
            Self::BuiltIn(language) => language.meta_var_char(),
            Self::PowerShell => '#',
            Self::Zig => '$',
        }
    }

    fn expando_char(&self) -> char {
        match self {
            Self::BuiltIn(language) => language.expando_char(),
            Self::PowerShell => '$',
            Self::Zig => '_',
        }
    }

    fn pre_process_pattern<'query>(&self, query: &'query str) -> Cow<'query, str> {
        match self {
            Self::BuiltIn(language) => language.pre_process_pattern(query),
            Self::PowerShell => preprocess_powershell_pattern(query),
            Self::Zig => preprocess_expando_pattern(self.expando_char(), query),
        }
    }

    fn extract_meta_var(&self, source: &str) -> Option<MetaVariable> {
        match self {
            Self::PowerShell => extract_powershell_meta_var(source),
            Self::BuiltIn(language) => language.extract_meta_var(source),
            Self::Zig => extract_expando_meta_var(source, self.expando_char()),
        }
    }

    fn build_pattern(&self, builder: &PatternBuilder<'_>) -> Result<Pattern, PatternError> {
        match self {
            Self::BuiltIn(language) => language.build_pattern(builder),
            Self::PowerShell => {
                let pattern = builder.build(|source| StrDoc::try_new(source, *self))?;
                if pattern.has_error() {
                    return Err(PatternError::Parse(
                        "invalid PowerShell structural pattern".to_owned(),
                    ));
                }
                Ok(pattern)
            }
            Self::Zig => builder.build(|source| StrDoc::try_new(source, *self)),
        }
    }
}

impl LanguageExt for BackendLanguage {
    fn get_ts_language(&self) -> TSLanguage {
        match self {
            Self::BuiltIn(language) => language.get_ts_language(),
            Self::PowerShell => tree_sitter_powershell::LANGUAGE.into(),
            Self::Zig => tree_sitter_zig::LANGUAGE.into(),
        }
    }

    fn injectable_languages(&self) -> Option<&'static [&'static str]> {
        match self {
            Self::BuiltIn(language) => language.injectable_languages(),
            Self::PowerShell | Self::Zig => None,
        }
    }

    fn extract_injections<L: LanguageExt>(
        &self,
        root: Node<'_, StrDoc<L>>,
    ) -> Vec<(String, Vec<TSRange>)> {
        match self {
            Self::BuiltIn(language) => language.extract_injections(root),
            Self::PowerShell | Self::Zig => Vec::new(),
        }
    }
}

const POWERSHELL_CAPTURE_PREFIX: &str = "$__BADBOX_CAPTURE_";

fn preprocess_powershell_pattern(query: &str) -> Cow<'_, str> {
    let mut output = String::with_capacity(query.len());
    let mut characters = query.char_indices().peekable();
    let mut quote = None;
    while let Some((_, character)) = characters.next() {
        if character == '`' && quote != Some('\'') {
            output.push(character);
            if let Some((_, escaped)) = characters.next() {
                output.push(escaped);
            }
            continue;
        }
        if let Some(active_quote) = quote {
            output.push(character);
            if character == active_quote {
                if active_quote == '\'' && characters.peek().is_some_and(|(_, next)| *next == '\'')
                {
                    if let Some((_, escaped_quote)) = characters.next() {
                        output.push(escaped_quote);
                    }
                } else {
                    quote = None;
                }
            }
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
            output.push(character);
            continue;
        }
        if character != '#' {
            output.push(character);
            continue;
        }
        let Some(&(_, first)) = characters.peek() else {
            output.push(character);
            continue;
        };
        if !first.is_ascii_alphabetic() && first != '_' {
            output.push(character);
            continue;
        }
        let mut name = String::new();
        while let Some(&(_, next)) = characters.peek() {
            if !next.is_ascii_alphanumeric() && next != '_' {
                break;
            }
            name.push(next);
            characters.next();
        }
        if name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_uppercase() || byte == b'_')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        {
            output.push_str(POWERSHELL_CAPTURE_PREFIX);
            output.push_str(&name);
        } else {
            output.push('(');
        }
    }
    Cow::Owned(output)
}

fn extract_expando_meta_var(source: &str, expando: char) -> Option<MetaVariable> {
    let ellipsis = std::iter::repeat_n(expando, 3).collect::<String>();
    if source == ellipsis {
        return Some(MetaVariable::Multiple);
    }
    if let Some(name) = source.strip_prefix(&ellipsis) {
        if !valid_meta_var_name(name) {
            return None;
        }
        return if name.starts_with('_') {
            Some(MetaVariable::Multiple)
        } else {
            Some(MetaVariable::MultiCapture(name.to_owned()))
        };
    }
    let name = source.strip_prefix(expando)?;
    let (name, named) = match name.strip_prefix(expando) {
        Some(name) => (name, false),
        None => (name, true),
    };
    if !valid_meta_var_name(name) {
        return None;
    }
    if name.starts_with('_') {
        Some(MetaVariable::Dropped(named))
    } else {
        Some(MetaVariable::Capture(name.to_owned(), named))
    }
}

fn valid_meta_var_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_uppercase() || byte == b'_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

fn extract_powershell_meta_var(source: &str) -> Option<MetaVariable> {
    let name = source.strip_prefix(POWERSHELL_CAPTURE_PREFIX)?;
    if name == "_" {
        Some(MetaVariable::Dropped(true))
    } else {
        Some(MetaVariable::Capture(name.to_owned(), true))
    }
}

fn preprocess_expando_pattern(expando: char, query: &str) -> Cow<'_, str> {
    let mut output = String::with_capacity(query.len());
    let mut dollar_count = 0;
    for character in query.chars() {
        if character == '$' {
            dollar_count += 1;
            continue;
        }
        let replace = matches!(character, 'A'..='Z' | '_') || dollar_count == 3;
        output.extend(std::iter::repeat_n(
            if replace { expando } else { '$' },
            dollar_count,
        ));
        dollar_count = 0;
        output.push(character);
    }
    output.extend(std::iter::repeat_n(
        if dollar_count == 3 { expando } else { '$' },
        dollar_count,
    ));
    Cow::Owned(output)
}

fn backend_language(language: Language) -> BackendLanguage {
    let built_in = match language {
        Language::Bash => SupportLang::Bash,
        Language::C => SupportLang::C,
        Language::Cpp => SupportLang::Cpp,
        Language::CSharp => SupportLang::CSharp,
        Language::Css => SupportLang::Css,
        Language::Dart => SupportLang::Dart,
        Language::Elixir => SupportLang::Elixir,
        Language::Rust => SupportLang::Rust,
        Language::Go => SupportLang::Go,
        Language::Haskell => SupportLang::Haskell,
        Language::Hcl => SupportLang::Hcl,
        Language::Html => SupportLang::Html,
        Language::Java => SupportLang::Java,
        Language::JavaScript => SupportLang::JavaScript,
        Language::Json => SupportLang::Json,
        Language::Kotlin => SupportLang::Kotlin,
        Language::Lua => SupportLang::Lua,
        Language::Markdown => SupportLang::Markdown,
        Language::Nix => SupportLang::Nix,
        Language::Php => SupportLang::Php,
        Language::PowerShell => return BackendLanguage::PowerShell,
        Language::Python => SupportLang::Python,
        Language::Ruby => SupportLang::Ruby,
        Language::Scala => SupportLang::Scala,
        Language::Solidity => SupportLang::Solidity,
        Language::Swift => SupportLang::Swift,
        Language::Tsx => SupportLang::Tsx,
        Language::TypeScript => SupportLang::TypeScript,
        Language::Yaml => SupportLang::Yaml,
        Language::Zig => return BackendLanguage::Zig,
    };
    BackendLanguage::BuiltIn(built_in)
}

fn compile_selector(
    selection: &StructuralSelection,
    source_language: Language,
    language: BackendLanguage,
) -> Result<Arc<CompiledStructuralSelector>> {
    let checked_pattern = |pattern: &str| -> Result<()> {
        ensure!(!pattern.trim().is_empty(), "pattern must not be empty");
        if source_language == Language::PowerShell {
            ensure!(
                !pattern.contains(POWERSHELL_CAPTURE_PREFIX),
                "PowerShell pattern uses Badbox's reserved capture marker"
            );
        }
        Ok(())
    };
    let matcher = match selection {
        StructuralSelection::Pattern(pattern) => {
            checked_pattern(pattern)?;
            CompiledSelector::Pattern(Box::new(Pattern::try_new(pattern, language)?))
        }
        StructuralSelection::Contextual { context, selector } => {
            checked_pattern(context)?;
            CompiledSelector::Pattern(Box::new(Pattern::contextual(context, selector, language)?))
        }
        StructuralSelection::Kind(kind) => {
            CompiledSelector::Kind(KindMatcher::try_new(kind, language)?)
        }
    };
    let potential_kinds = match &matcher {
        CompiledSelector::Pattern(pattern) => pattern.potential_kinds(),
        CompiledSelector::Kind(kind) => kind.potential_kinds(),
    }
    .map(|kinds| kinds.iter().collect());
    Ok(Arc::new(CompiledStructuralSelector {
        selection: selection.clone(),
        matcher,
        potential_kinds,
    }))
}

fn compile_text_matcher(
    operator: TextOperator,
    values: &[TextValue],
) -> Result<CompiledTextMatcher> {
    let values = values
        .iter()
        .map(|value| match value {
            TextValue::Literal(value) => Ok(value.clone()),
            TextValue::Parameter(name) => bail!("text parameter {name} is unresolved"),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(match operator {
        TextOperator::Equal => {
            ensure!(values.len() == 1, "text equality requires one value");
            CompiledTextMatcher::Equal(values[0].clone())
        }
        TextOperator::NotEqual => {
            ensure!(values.len() == 1, "text inequality requires one value");
            CompiledTextMatcher::NotEqual(values[0].clone())
        }
        TextOperator::In => CompiledTextMatcher::In(values.to_vec()),
        TextOperator::NotIn => CompiledTextMatcher::NotIn(values.to_vec()),
        TextOperator::Matches => {
            ensure!(values.len() == 1, "text regex requires one value");
            CompiledTextMatcher::Regex(Regex::new(&values[0])?)
        }
    })
}

fn intern_selector(
    selector: &Arc<CompiledStructuralSelector>,
    ids: &mut BTreeMap<StructuralSelection, usize>,
    selectors: &mut Vec<Arc<CompiledStructuralSelector>>,
    primary_uses: &mut Vec<Vec<usize>>,
    needs_ranges: &mut Vec<bool>,
    ordering_uses: &mut Vec<Vec<RelationUse>>,
    correlated_range_uses: &mut Vec<Vec<RelationUse>>,
) -> usize {
    if let Some(id) = ids.get(&selector.selection) {
        return *id;
    }
    let id = selectors.len();
    ids.insert(selector.selection.clone(), id);
    selectors.push(Arc::clone(selector));
    primary_uses.push(Vec::new());
    needs_ranges.push(false);
    ordering_uses.push(Vec::new());
    correlated_range_uses.push(Vec::new());
    id
}

impl StructuralBackend for AstGrepBackend {
    type CompiledRule = CompiledRule;
    type ExecutionKey = ExecutionKey;
    type FinderPlan = FinderPlan;
    type ParsedFile = ParsedFile;

    fn compile(rule: Rule) -> Result<CompiledRule> {
        let language = backend_language(rule.language);
        let selector = compile_selector(&rule.selection, rule.language, language)?;
        let mut text_conditions = Vec::new();
        let mut relations = Vec::new();
        // Parameter values are resolved here, so the execution key holds literals only.
        let mut resolved_conditions = rule.conditions.clone();
        for condition in &mut resolved_conditions {
            if let Condition::Text { values, .. } = condition {
                for value in values {
                    if let TextValue::Parameter(name) = value {
                        let Some(ParameterValue::String(resolved)) = rule.parameters.get(name)
                        else {
                            bail!("rule {} has invalid text parameter {name}", rule.id);
                        };
                        *value = TextValue::Literal(resolved.clone());
                    }
                }
            }
        }
        for condition in &resolved_conditions {
            match condition {
                Condition::Text {
                    capture,
                    operator,
                    values,
                } => text_conditions.push(CompiledTextCondition {
                    capture: capture.clone(),
                    matcher: compile_text_matcher(*operator, values).with_context(|| {
                        format!("rule {} has an invalid text condition", rule.id)
                    })?,
                }),
                Condition::Relation {
                    target,
                    relation,
                    require_all,
                    across_nested_blocks,
                    selections,
                    shared_captures,
                } => {
                    ensure!(
                        shared_captures.len() == selections.len(),
                        "rule {} has inconsistent relational capture metadata",
                        rule.id
                    );
                    if relation.is_ordering() {
                        ensure!(
                            sequence_container_kinds(rule.language).is_some(),
                            "rule {} uses follows or precedes, which is not mapped for {:?} yet",
                            rule.id,
                            rule.language
                        );
                    }
                    relations.push(CompiledRelationCondition {
                        target: *target,
                        relation: *relation,
                        require_all: *require_all,
                        across_nested_blocks: *across_nested_blocks,
                        selectors: selections
                            .iter()
                            .map(|selection| compile_selector(selection, rule.language, language))
                            .collect::<Result<_>>()?,
                        shared_captures: shared_captures.clone(),
                    });
                }
            }
        }
        let owners = rule
            .scope
            .nearest_ancestor_kinds()
            .iter()
            .map(|kind| KindMatcher::try_new(kind, language))
            .collect::<Result<Vec<_>, _>>()?;
        let mut owner_key = rule.scope.nearest_ancestor_kinds().to_vec();
        owner_key.sort();
        owner_key.dedup();
        let execution_key = ExecutionKey {
            language: rule.language,
            selector: rule.selection.clone(),
            conditions: resolved_conditions,
            owners: owner_key,
            file_fallback: rule.scope.falls_back_to_file(),
        };
        let mut capture_offset = 0;
        let relation_capture_offsets = relations
            .iter()
            .map(|relation| {
                let offset = capture_offset;
                capture_offset += relation.shared_captures.len();
                offset
            })
            .collect();
        Ok(CompiledRule {
            file_fallback: rule.scope.falls_back_to_file(),
            across_nested_blocks: relations
                .iter()
                .any(|relation| relation.across_nested_blocks),
            rule,
            selector,
            owners,
            text_conditions,
            relations,
            relation_capture_offsets,
            execution_key,
        })
    }

    fn rule(compiled: &CompiledRule) -> &Rule {
        &compiled.rule
    }

    fn execution_key(compiled: &CompiledRule) -> &ExecutionKey {
        &compiled.execution_key
    }

    fn plan(rules: &[&CompiledRule]) -> FinderPlan {
        let mut ids = BTreeMap::new();
        let mut selectors = Vec::new();
        let mut primary_uses = Vec::new();
        let mut needs_ranges = Vec::new();
        let mut ordering_uses = Vec::new();
        let mut correlated_range_uses = Vec::new();
        let mut relation_selectors = Vec::with_capacity(rules.len());
        let mut rules_need_sequence = vec![false; rules.len()];
        let mut rules_need_correlation = vec![false; rules.len()];
        for (rule_index, rule) in rules.iter().enumerate() {
            let primary = intern_selector(
                &rule.selector,
                &mut ids,
                &mut selectors,
                &mut primary_uses,
                &mut needs_ranges,
                &mut ordering_uses,
                &mut correlated_range_uses,
            );
            primary_uses[primary].push(rule_index);
            relation_selectors.push(
                rule.relations
                    .iter()
                    .enumerate()
                    .map(|(relation_index, relation)| {
                        let ordering = relation.relation.is_ordering();
                        rules_need_sequence[rule_index] |= ordering;
                        rules_need_correlation[rule_index] |= relation
                            .shared_captures
                            .iter()
                            .any(|captures| !captures.is_empty());
                        relation
                            .selectors
                            .iter()
                            .enumerate()
                            .map(|(selection_index, selector)| {
                                let id = intern_selector(
                                    selector,
                                    &mut ids,
                                    &mut selectors,
                                    &mut primary_uses,
                                    &mut needs_ranges,
                                    &mut ordering_uses,
                                    &mut correlated_range_uses,
                                );
                                if ordering {
                                    ordering_uses[id].push(RelationUse {
                                        rule_index,
                                        relation_index,
                                        selection_index,
                                    });
                                } else if !relation.shared_captures[selection_index].is_empty() {
                                    correlated_range_uses[id].push(RelationUse {
                                        rule_index,
                                        relation_index,
                                        selection_index,
                                    });
                                } else {
                                    needs_ranges[id] = true;
                                }
                                id
                            })
                            .collect()
                    })
                    .collect(),
            );
        }
        let mut by_kind: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut any_kind = Vec::new();
        for (id, selector) in selectors.iter().enumerate() {
            if let Some(kinds) = &selector.potential_kinds {
                for kind in kinds {
                    by_kind.entry(*kind).or_default().push(id);
                }
            } else {
                any_kind.push(id);
            }
        }
        FinderPlan {
            selectors,
            primary_uses,
            relation_selectors,
            ordering_uses,
            correlated_range_uses,
            rules_need_sequence,
            rules_need_correlation,
            needs_ranges,
            by_kind,
            any_kind,
        }
    }

    fn parse(source: &str, language: Language) -> Result<ParsedFile> {
        let ast = backend_language(language).ast_grep(source);
        ensure!(
            !ast.root().get_inner_node().has_error(),
            "syntax errors; file skipped (no partial findings)"
        );
        Ok(ParsedFile(ast))
    }

    fn select_many(
        file: &ParsedFile,
        rules: &[&CompiledRule],
        plan: &FinderPlan,
        profile: bool,
    ) -> Selection {
        let started = Instant::now();
        let mut ownership = Duration::ZERO;
        let mut matches: Vec<Vec<CandidateMatch>> = (0..rules.len()).map(|_| Vec::new()).collect();
        debug_assert_eq!(rules.len(), plan.relation_selectors.len());
        let mut selector_ranges = vec![Vec::new(); plan.selectors.len()];
        let mut capture_interner = CaptureInterner::default();
        let mut ordering_facts = rules
            .iter()
            .map(|rule| {
                rule.relations
                    .iter()
                    .map(|relation| vec![Vec::new(); relation.selectors.len()])
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let mut correlated_range_facts = rules
            .iter()
            .map(|rule| {
                rule.relations
                    .iter()
                    .map(|relation| vec![Vec::new(); relation.selectors.len()])
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let file_range = ByteRange {
            start: 0,
            end: file.0.source().len(),
        };
        for candidate in file.0.root().dfs() {
            let kind = usize::from(candidate.kind_id());
            let selector_ids = plan
                .by_kind
                .get(&kind)
                .into_iter()
                .flatten()
                .chain(&plan.any_kind);
            for &selector_id in selector_ids {
                let Some(matched) =
                    match_candidate(&plan.selectors[selector_id], candidate.clone())
                else {
                    continue;
                };
                if plan.needs_ranges[selector_id] {
                    selector_ranges[selector_id].push((byte_range(&matched), matched.kind_id()));
                }
                for range_use in &plan.correlated_range_uses[selector_id] {
                    let rule = rules[range_use.rule_index];
                    let shared_captures = &rule.relations[range_use.relation_index].shared_captures
                        [range_use.selection_index];
                    if let Some(correlation_id) = capture_interner.intern(&matched, shared_captures)
                    {
                        correlated_range_facts[range_use.rule_index][range_use.relation_index]
                            [range_use.selection_index]
                            .push(RangeFact {
                                range: byte_range(&matched),
                                kind: matched.kind_id(),
                                correlation_id,
                            });
                    }
                }
                let ordering_started = (!plan.ordering_uses[selector_id].is_empty())
                    .then(|| profile.then(Instant::now))
                    .flatten();
                for ordering_use in &plan.ordering_uses[selector_id] {
                    let rule = rules[ordering_use.rule_index];
                    let shared_captures = &rule.relations[ordering_use.relation_index]
                        .shared_captures[ordering_use.selection_index];
                    let correlation_id = capture_interner.intern(&matched, shared_captures);
                    if !shared_captures.is_empty() && correlation_id.is_none() {
                        continue;
                    }
                    let Some((owner, owner_node)) = find_owner(rule, &matched, file_range) else {
                        continue;
                    };
                    let sequence = sequence_context(rule, &matched, owner_node.as_ref());
                    if let Some(sequence) = sequence {
                        ordering_facts[ordering_use.rule_index][ordering_use.relation_index]
                            [ordering_use.selection_index]
                            .push(OrderingFact {
                                owner,
                                sequence,
                                correlation_id,
                            });
                    }
                }
                if let Some(ordering_started) = ordering_started {
                    ownership += ordering_started.elapsed();
                }
                for &rule_index in &plan.primary_uses[selector_id] {
                    let rule = rules[rule_index];
                    if !text_conditions_match(rule, &matched) {
                        continue;
                    }
                    let owner_started = profile.then(Instant::now);
                    let Some((owner, owner_node)) = find_owner(rule, &matched, file_range) else {
                        if let Some(owner_started) = owner_started {
                            ownership += owner_started.elapsed();
                        }
                        continue;
                    };
                    matches[rule_index].push(CandidateMatch {
                        matched: OwnedMatch {
                            range: byte_range(&matched),
                            owner,
                        },
                        kind: matched.kind_id(),
                        sequence: plan.rules_need_sequence[rule_index]
                            .then(|| sequence_context(rule, &matched, owner_node.as_ref()))
                            .flatten(),
                        correlation_ids: if plan.rules_need_correlation[rule_index] {
                            primary_correlation_ids(rule, &matched, &mut capture_interner)
                        } else {
                            Vec::new()
                        },
                    });
                    if let Some(owner_started) = owner_started {
                        ownership += owner_started.elapsed();
                    }
                }
            }
        }
        for (index, rule) in rules.iter().enumerate() {
            let mut group_cache = HashMap::new();
            matches[index].retain(|matched| {
                relations_match(
                    rule,
                    matched,
                    &plan.relation_selectors[index],
                    &selector_ranges,
                    &correlated_range_facts[index],
                    &ordering_facts[index],
                    &mut group_cache,
                )
            });
        }
        let matches = matches
            .into_iter()
            .map(|matches| {
                matches
                    .into_iter()
                    .map(|candidate| candidate.matched)
                    .collect()
            })
            .collect();
        let total = if profile {
            started.elapsed()
        } else {
            Duration::ZERO
        };
        Selection {
            matches,
            selector_executions: plan.selectors.len(),
            timings: SelectionTimings {
                matching: total.saturating_sub(ownership),
                ownership,
            },
        }
    }
}

fn match_candidate<'tree>(
    selector: &CompiledStructuralSelector,
    candidate: Node<'tree, StrDoc<BackendLanguage>>,
) -> Option<NodeMatch<'tree, StrDoc<BackendLanguage>>> {
    match &selector.matcher {
        CompiledSelector::Pattern(pattern) => pattern.match_node(candidate),
        CompiledSelector::Kind(kind) => kind.match_node(candidate),
    }
}

fn text_conditions_match(
    rule: &CompiledRule,
    matched: &NodeMatch<'_, StrDoc<BackendLanguage>>,
) -> bool {
    rule.text_conditions.iter().all(|condition| {
        let Some(capture) = matched.get_env().get_match(&condition.capture) else {
            return false;
        };
        let text = capture.text();
        match &condition.matcher {
            CompiledTextMatcher::Equal(value) => text == value.as_str(),
            CompiledTextMatcher::NotEqual(value) => text != value.as_str(),
            CompiledTextMatcher::In(values) => values.iter().any(|value| text == value.as_str()),
            CompiledTextMatcher::NotIn(values) => values.iter().all(|value| text != value.as_str()),
            CompiledTextMatcher::Regex(regex) => regex.is_match(&text),
        }
    })
}

impl CaptureInterner {
    fn intern(
        &mut self,
        matched: &NodeMatch<'_, StrDoc<BackendLanguage>>,
        captures: &[String],
    ) -> Option<u32> {
        if captures.is_empty() {
            return None;
        }
        let mut tuple = Vec::with_capacity(captures.len());
        for capture in captures {
            let text = matched.get_env().get_match(capture)?.text();
            let value_id = if let Some(value_id) = self.values.get(text.as_ref()) {
                *value_id
            } else {
                let value_id = u32::try_from(self.values.len()).ok()?;
                self.values.insert(text.into_owned(), value_id);
                value_id
            };
            tuple.push(value_id);
        }
        if let Some(tuple_id) = self.tuples.get(&tuple) {
            return Some(*tuple_id);
        }
        let tuple_id = u32::try_from(self.tuples.len()).ok()?;
        self.tuples.insert(tuple, tuple_id);
        Some(tuple_id)
    }
}

fn primary_correlation_ids(
    rule: &CompiledRule,
    matched: &NodeMatch<'_, StrDoc<BackendLanguage>>,
    interner: &mut CaptureInterner,
) -> Vec<Option<u32>> {
    let count = rule
        .relations
        .iter()
        .map(|relation| relation.shared_captures.len())
        .sum();
    let mut ids = Vec::with_capacity(count);
    for relation in &rule.relations {
        for captures in &relation.shared_captures {
            ids.push(interner.intern(matched, captures));
        }
    }
    ids
}

fn relations_match(
    rule: &CompiledRule,
    candidate: &CandidateMatch,
    relation_selectors: &[Vec<usize>],
    selector_ranges: &[Vec<(ByteRange, u16)>],
    correlated_range_facts: &[Vec<Vec<RangeFact>>],
    ordering_facts: &[Vec<Vec<OrderingFact>>],
    group_cache: &mut HashMap<(usize, usize, usize, GroupCorrelationKey), bool>,
) -> bool {
    rule.relations
        .iter()
        .enumerate()
        .all(|(index, relation)| match relation.relation {
            ordering if ordering.is_ordering() => ordering_relation_matches(
                relation,
                candidate,
                &ordering_facts[index],
                rule.relation_capture_offsets[index],
            ),
            _ => {
                let primary_correlations = if candidate.correlation_ids.is_empty() {
                    &[][..]
                } else {
                    let offset = rule.relation_capture_offsets[index];
                    &candidate.correlation_ids[offset..offset + relation.shared_captures.len()]
                };
                match relation.target {
                    RelationTarget::Match => relation_matches(
                        relation,
                        candidate.matched.range,
                        Some(candidate.kind),
                        &relation_selectors[index],
                        selector_ranges,
                        &correlated_range_facts[index],
                        primary_correlations,
                    ),
                    RelationTarget::Group => {
                        let correlation_key = group_correlation_key(relation, primary_correlations);
                        *group_cache
                            .entry((
                                index,
                                candidate.matched.owner.range.start,
                                candidate.matched.owner.range.end,
                                correlation_key,
                            ))
                            .or_insert_with(|| {
                                relation_matches(
                                    relation,
                                    candidate.matched.owner.range,
                                    None,
                                    &relation_selectors[index],
                                    selector_ranges,
                                    &correlated_range_facts[index],
                                    primary_correlations,
                                )
                            })
                    }
                }
            }
        })
}

fn group_correlation_key(
    relation: &CompiledRelationCondition,
    primary_correlations: &[Option<u32>],
) -> GroupCorrelationKey {
    if relation.shared_captures.iter().all(Vec::is_empty) {
        GroupCorrelationKey::None
    } else if primary_correlations.len() == 1 {
        GroupCorrelationKey::Single(primary_correlations[0])
    } else {
        GroupCorrelationKey::Many(primary_correlations.to_vec())
    }
}

fn ordering_relation_matches(
    relation: &CompiledRelationCondition,
    candidate: &CandidateMatch,
    selections: &[Vec<OrderingFact>],
    correlation_offset: usize,
) -> bool {
    let negated = matches!(
        relation.relation,
        Relation::NotFollows | Relation::NotPrecedes
    );
    // A match outside any statement list has nothing before or after it.
    let Some(primary) = &candidate.sequence else {
        return negated;
    };
    let selection_matches = |(selection_index, facts): (usize, &Vec<OrderingFact>)| {
        facts.iter().any(|fact| {
            let shared_captures = &relation.shared_captures[selection_index];
            let captures_match = shared_captures.is_empty()
                || candidate
                    .correlation_ids
                    .get(correlation_offset + selection_index)
                    .copied()
                    .flatten()
                    .is_some_and(|primary| fact.correlation_id == Some(primary));
            fact.owner.is_file == candidate.matched.owner.is_file
                && same_range(fact.owner.range, candidate.matched.owner.range)
                && captures_match
                && statements_in_shared_block(
                    &fact.sequence,
                    primary,
                    relation.across_nested_blocks,
                )
                .is_some_and(|(related, primary)| match relation.relation {
                    Relation::Follows | Relation::NotFollows => related.end <= primary.start,
                    Relation::Precedes | Relation::NotPrecedes => related.start >= primary.end,
                    _ => unreachable!("only ordering relations use ordering facts"),
                })
        })
    };
    let matched = if relation.require_all {
        selections.iter().enumerate().all(selection_matches)
    } else {
        selections.iter().enumerate().any(selection_matches)
    };
    matched != negated
}

fn relation_matches(
    relation: &CompiledRelationCondition,
    target: ByteRange,
    target_kind: Option<u16>,
    selector_ids: &[usize],
    selector_ranges: &[Vec<(ByteRange, u16)>],
    correlated_facts: &[Vec<RangeFact>],
    primary_correlations: &[Option<u32>],
) -> bool {
    let range_matches = |range: ByteRange, kind: u16| match relation.target {
        // A match is not inside itself. A wrapper of another kind with the same range is.
        RelationTarget::Match => {
            contains(range, target) && !(same_range(range, target) && Some(kind) == target_kind)
        }
        RelationTarget::Group => contains(target, range),
    };
    let selection_matches = |(selection_index, selector_id): (usize, &usize)| {
        if relation.shared_captures[selection_index].is_empty() {
            selector_ranges[*selector_id]
                .iter()
                .any(|&(range, kind)| range_matches(range, kind))
        } else {
            let Some(primary_id) = primary_correlations.get(selection_index).copied().flatten()
            else {
                return false;
            };
            correlated_facts[selection_index].iter().any(|fact| {
                fact.correlation_id == primary_id && range_matches(fact.range, fact.kind)
            })
        }
    };
    let matched = if relation.require_all {
        selector_ids.iter().enumerate().all(selection_matches)
    } else {
        selector_ids.iter().enumerate().any(selection_matches)
    };
    match relation.relation {
        Relation::Has | Relation::Inside => matched,
        Relation::Lacks | Relation::NotInside => !matched,
        Relation::Follows | Relation::Precedes | Relation::NotFollows | Relation::NotPrecedes => {
            unreachable!("ordering relations use statement contexts")
        }
    }
}

/// The nearest owning ancestor, or the whole file when the rule groups by `callable or file`.
/// The node is absent for a file owner.
fn find_owner<'tree>(
    rule: &CompiledRule,
    matched: &NodeMatch<'tree, StrDoc<BackendLanguage>>,
    file: ByteRange,
) -> Option<(RawOwner, Option<Node<'tree, StrDoc<BackendLanguage>>>)> {
    let node = matched
        .ancestors()
        .find(|ancestor| rule.owners.iter().any(|kind| ancestor.matches(kind)));
    let owner = match &node {
        Some(node) => RawOwner {
            range: byte_range(node),
            is_file: false,
        },
        None if rule.file_fallback => RawOwner {
            range: file,
            is_file: true,
        },
        None => return None,
    };
    Some((owner, node))
}

fn sequence_context(
    rule: &CompiledRule,
    node: &Node<'_, StrDoc<BackendLanguage>>,
    owner: Option<&Node<'_, StrDoc<BackendLanguage>>>,
) -> Option<Sequence> {
    let containers = sequence_container_kinds(rule.rule.language)?;
    let mut statement = node.clone();
    let mut inside_owner = true;
    let mut sequence: Option<Sequence> = None;
    for ancestor in node.ancestors() {
        if owner.is_some_and(|owner| owner.node_id() == ancestor.node_id()) {
            inside_owner = false;
        }
        if sequence.is_some() && !inside_owner {
            break;
        }
        // The file's root lists the top-level statements that a file owner orders.
        if containers.iter().any(|kind| ancestor.kind() == *kind)
            || (rule.file_fallback && ancestor.parent().is_none())
        {
            let context = SequenceContext {
                statement: byte_range(&statement),
                block: byte_range(&ancestor),
            };
            match &mut sequence {
                Some(sequence) => sequence.enclosing.push(context),
                None => {
                    sequence = Some(Sequence {
                        nearest: context,
                        enclosing: Vec::new(),
                    });
                }
            }
            if !rule.across_nested_blocks {
                break;
            }
        }
        statement = ancestor;
    }
    sequence
}

/// The statements that hold `related` and `primary` in one common block. Without `nested`, both
/// matches must have the same nearest block. With it, the deeper match is lifted to its enclosing
/// statement when its block is nested in the other's. Sibling blocks have no common block here.
fn statements_in_shared_block(
    related: &Sequence,
    primary: &Sequence,
    nested: bool,
) -> Option<(ByteRange, ByteRange)> {
    let statement_in = |sequence: &Sequence, block: ByteRange| {
        let enclosing = if nested {
            sequence.enclosing.as_slice()
        } else {
            &[]
        };
        std::iter::once(&sequence.nearest)
            .chain(enclosing)
            .find(|context| same_range(context.block, block))
            .map(|context| context.statement)
    };
    if let Some(statement) = statement_in(related, primary.nearest.block) {
        return Some((statement, primary.nearest.statement));
    }
    statement_in(primary, related.nearest.block)
        .map(|statement| (related.nearest.statement, statement))
}

fn same_range(left: ByteRange, right: ByteRange) -> bool {
    left.start == right.start && left.end == right.end
}

/// Statement-list nodes per language. Switch cases are lists of their own so that statements in
/// different cases never order against each other.
fn sequence_container_kinds(language: Language) -> Option<&'static [&'static str]> {
    match language {
        Language::Rust | Language::Zig => Some(&["block"]),
        Language::Go | Language::PowerShell => Some(&["statement_list"]),
        Language::TypeScript | Language::Tsx | Language::JavaScript => {
            Some(&["statement_block", "switch_case", "switch_default"])
        }
        Language::Python | Language::Lua => Some(&["block"]),
        Language::Java => Some(&["block", "constructor_body", "switch_block_statement_group"]),
        Language::C | Language::Cpp => Some(&["compound_statement", "case_statement"]),
        Language::CSharp => Some(&["block", "switch_section"]),
        Language::Php => Some(&[
            "compound_statement",
            "colon_block",
            "case_statement",
            "default_statement",
        ]),
        Language::Kotlin | Language::Swift => Some(&["statements"]),
        Language::Dart => Some(&["block", "switch_statement_case", "switch_statement_default"]),
        Language::Bash => Some(&["compound_statement", "do_group", "case_item"]),
        Language::Ruby => Some(&[
            "body_statement",
            "block_body",
            "then",
            "else",
            "do",
            "begin",
            "ensure",
        ]),
        _ => None,
    }
}

fn contains(outer: ByteRange, inner: ByteRange) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

fn byte_range(node: &Node<'_, StrDoc<BackendLanguage>>) -> ByteRange {
    let range = node.range();
    ByteRange {
        start: range.start,
        end: range.end,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern_match_count(source: &str, pattern: &str) -> usize {
        let language = BackendLanguage::PowerShell;
        let ast = language.ast_grep(source);
        let pattern = Pattern::try_new(pattern, language).expect("pattern compiles");
        ast.root().find_all(&pattern).count()
    }

    #[test]
    fn all_ast_grep_builtin_languages_parse() {
        let cases = [
            (Language::Bash, "echo hi\n"),
            (Language::C, "int value;\n"),
            (Language::Cpp, "int value;\n"),
            (Language::CSharp, "class Example {}\n"),
            (Language::Css, ".example { color: red; }\n"),
            (Language::Dart, "void main() {}\n"),
            (Language::Elixir, "value = 1\n"),
            (Language::Go, "package example\n"),
            (Language::Haskell, "value = 1\n"),
            (Language::Hcl, "value = 1\n"),
            (Language::Html, "<div></div>\n"),
            (Language::Java, "class Example {}\n"),
            (Language::JavaScript, "const value = 1;\n"),
            (Language::Json, "{\"value\": 1}\n"),
            (Language::Kotlin, "val value = 1\n"),
            (Language::Lua, "local value = 1\n"),
            (Language::Markdown, "# Title\n"),
            (Language::Nix, "{ value = 1; }\n"),
            (Language::Php, "<?php $value = 1;\n"),
            (
                Language::PowerShell,
                "function Example { Write-Output $value }\n",
            ),
            (Language::Python, "value = 1\n"),
            (Language::Ruby, "value = 1\n"),
            (Language::Rust, "fn main() {}\n"),
            (Language::Scala, "val value = 1\n"),
            (Language::Solidity, "contract Example {}\n"),
            (Language::Swift, "let value = 1\n"),
            (Language::Tsx, "const value = <div />;\n"),
            (Language::TypeScript, "const value: number = 1;\n"),
            (Language::Yaml, "value: 1\n"),
            (Language::Zig, "pub fn main() void {}\n"),
        ];

        assert_eq!(cases.len(), Language::ALL.len());
        for (language, source) in cases {
            AstGrepBackend::parse(source, language)
                .unwrap_or_else(|error| panic!("{language:?} did not parse: {error:#}"));
        }
    }

    #[test]
    fn powershell_patterns_keep_source_variables_literal_and_use_hash_captures() {
        let source = r##"
function Example {
    Write-Output $message
    Write-Output $other
    Write-Output $MESSAGE
    Write-Output "#VALUE"
    Write-Output '#OTHER'
}
"##;

        assert_eq!(pattern_match_count(source, "Write-Output $message"), 1);
        assert_eq!(pattern_match_count(source, "Write-Output $MESSAGE"), 1);
        assert_eq!(pattern_match_count(source, "Write-Output \"#VALUE\""), 1);
        assert_eq!(pattern_match_count(source, "Write-Output '#OTHER'"), 1);
        assert_eq!(pattern_match_count(source, "Write-Output #VALUE"), 5);
    }

    #[test]
    fn powershell_repeated_capture_requires_the_same_syntax() {
        let source = r#"
function Example {
    Compare-Values $left $left
    Compare-Values $left $right
}
"#;

        assert_eq!(
            pattern_match_count(source, "Compare-Values #VALUE #VALUE"),
            1
        );
    }

    #[test]
    fn powershell_rejects_lowercase_hash_capture_names() {
        let language = BackendLanguage::PowerShell;
        assert!(Pattern::try_new("Write-Output #value", language).is_err());
    }

    #[test]
    fn powershell_rejects_the_internal_capture_marker_as_literal_syntax() {
        use crate::rule_ir::{Aggregation, Evidence, Scope, Threshold};

        let rule = Rule {
            id: "powershell/internal-marker".to_owned(),
            language: Language::PowerShell,
            summary: "test".to_owned(),
            severity: crate::model::Severity::Info,
            message: vec![crate::rule_ir::MessagePart::Text("test".to_owned())],
            help: None,
            docs: None,
            parameters: Default::default(),
            threshold_parameter: None,
            selection: StructuralSelection::Pattern(
                "Write-Output $__BADBOX_CAPTURE_VALUE".to_owned(),
            ),
            conditions: Vec::new(),
            scope: Scope::NearestAncestor(vec!["function_statement".to_owned()]),
            aggregation: Aggregation::Count,
            threshold: Threshold::GreaterThan(0),
            evidence: Evidence {
                subject: "test".to_owned(),
            },
        };

        assert!(AstGrepBackend::compile(rule).is_err());
    }

    #[test]
    fn correlates_captures_in_group_and_containment_relations_without_cache_collisions() {
        let select_count = |rule_source: &str, code: &str| -> usize {
            let rules = crate::frontends::dsl::compile(rule_source).expect("rule compiles");
            let compiled = rules
                .into_iter()
                .map(AstGrepBackend::compile)
                .collect::<Result<Vec<_>>>()
                .expect("backend compiles");
            let refs = compiled.iter().collect::<Vec<_>>();
            let plan = AstGrepBackend::plan(&refs);
            let parsed = AstGrepBackend::parse(code, Language::Python).expect("python parses");
            let selection = AstGrepBackend::select_many(&parsed, &refs, &plan, false);
            selection.matches[0].len()
        };

        let lacks_rule = r#"#badbox 1
rule python/unclosed-handle for python {
  summary "unclosed handle"
  find code(h) `h = open_handle()`
  group by nearest callable
  where group lacks any { code(h) `h.close()` }
  when count > 0
  report {
    severity warning
    message "unclosed"
    evidence "handles"
  }
}
"#;
        // Same owner has two handles: `a` is closed, `b` is not. Cache must not conflate them.
        let python_lacks = r#"
def work():
    a = open_handle()
    b = open_handle()
    a.close()
"#;
        assert_eq!(select_count(lacks_rule, python_lacks), 1);

        let inside_rule = r#"#badbox 1
rule python/locked-write for python {
  summary "locked write"
  find code(h) `h.write()`
  group by nearest callable
  where match inside any { code(h, body) `with_lock(h, body)` }
  when count > 0
  report {
    severity info
    message "locked"
    evidence "writes"
  }
}
"#;
        let not_inside_rule = r#"#badbox 1
rule python/unlocked-write for python {
  summary "unlocked write"
  find code(h) `h.write()`
  group by nearest callable
  where match not inside any { code(h, body) `with_lock(h, body)` }
  when count > 0
  report {
    severity warning
    message "unlocked"
    evidence "writes"
  }
}
"#;
        let python_inside = r#"
def work():
    with_lock(a, a.write())
    with_lock(b, a.write())
"#;
        assert_eq!(select_count(inside_rule, python_inside), 1);
        assert_eq!(select_count(not_inside_rule, python_inside), 1);
    }
}
