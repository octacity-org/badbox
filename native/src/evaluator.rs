//! Language-independent grouping and threshold evaluation over plain source facts.

use crate::{
    model::{CompactFinding, OwnedMatch, Position},
    rule_ir::{Aggregation, Rule},
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

pub struct Evaluation {
    pub findings: Vec<CompactFinding>,
    pub finding_count: usize,
    pub suppressed_count: usize,
    pub aggregation: Duration,
    pub output_build: Duration,
}

pub struct EvaluationOptions<'a> {
    pub file_id: u32,
    pub rule_id: u32,
    pub threshold: u32,
    pub max_findings: usize,
    pub profile: bool,
    /// Whether an inline comment suppresses findings at the line of this byte offset. It is asked
    /// for the owner's start and for the anchor's start.
    pub suppressed: &'a dyn Fn(usize) -> bool,
}

pub fn evaluate(
    rule: &Rule,
    matches: &[OwnedMatch],
    options: EvaluationOptions<'_>,
) -> Result<Evaluation> {
    match rule.aggregation {
        Aggregation::Count => count(matches, options),
    }
}

fn count(matches: &[OwnedMatch], options: EvaluationOptions<'_>) -> Result<Evaluation> {
    let started = Instant::now();
    let mut groups: HashMap<(u64, bool), Vec<u64>> = HashMap::new();
    for matched in matches {
        groups
            .entry((
                pack_range(matched.owner.range.start, matched.owner.range.end)?,
                matched.owner.is_file,
            ))
            .or_default()
            .push(pack_range(matched.range.start, matched.range.end)?);
    }
    // Owner order decides which findings survive max_findings, so it must not follow hash order.
    let mut groups = groups.into_iter().collect::<Vec<_>>();
    groups.sort_unstable_by_key(|(owner, _)| *owner);
    let mut findings = Vec::with_capacity(groups.len().min(options.max_findings));
    let mut finding_count = 0;
    let mut suppressed_count = 0;
    let mut output_build = Duration::ZERO;
    for ((owner, _), mut ranges) in groups {
        ranges.sort_unstable();
        ranges.dedup();
        let observed = ranges.len();
        if observed <= options.threshold as usize {
            continue;
        }
        let (owner_start, owner_end) = unpack_range(owner);
        let (anchor_start, anchor_end) = unpack_range(ranges[0]);
        if (options.suppressed)(owner_start as usize) || (options.suppressed)(anchor_start as usize)
        {
            suppressed_count += 1;
            continue;
        }
        finding_count += 1;
        if findings.len() >= options.max_findings {
            continue;
        }
        let output_started = options.profile.then(Instant::now);
        findings.push(CompactFinding {
            file_id: options.file_id,
            rule_id: options.rule_id,
            owner_start,
            owner_end,
            observed: u32::try_from(observed).context("observed count exceeds u32")?,
            start: Position::default(),
            end: Position::default(),
            anchor_start,
            anchor_end,
            anchor_start_pos: Position::default(),
            anchor_end_pos: Position::default(),
        });
        if let Some(output_started) = output_started {
            output_build += output_started.elapsed();
        }
    }
    let total = if options.profile {
        started.elapsed()
    } else {
        Duration::ZERO
    };
    Ok(Evaluation {
        findings,
        finding_count,
        suppressed_count,
        aggregation: total.saturating_sub(output_build),
        output_build,
    })
}

fn pack_range(start: usize, end: usize) -> Result<u64> {
    let start = u32::try_from(start).context("range start exceeds u32")?;
    let end = u32::try_from(end).context("range end exceeds u32")?;
    Ok((u64::from(start) << 32) | u64::from(end))
}

fn unpack_range(range: u64) -> (u32, u32) {
    ((range >> 32) as u32, range as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ByteRange, RawOwner};

    fn matched(owner: (usize, usize), selected: (usize, usize)) -> OwnedMatch {
        OwnedMatch {
            owner: RawOwner {
                range: ByteRange {
                    start: owner.0,
                    end: owner.1,
                },
                is_file: false,
            },
            range: ByteRange {
                start: selected.0,
                end: selected.1,
            },
        }
    }

    #[test]
    fn count_deduplicates_selected_ranges_per_owner() {
        let matches = [
            matched((10, 100), (20, 30)),
            matched((10, 100), (20, 30)),
            matched((10, 100), (40, 50)),
        ];
        let evaluation = count(
            &matches,
            EvaluationOptions {
                file_id: 3,
                rule_id: 7,
                threshold: 1,
                max_findings: usize::MAX,
                profile: false,
                suppressed: &|_| false,
            },
        )
        .expect("evaluation succeeds");

        assert_eq!(evaluation.finding_count, 1);
        assert_eq!(evaluation.findings.len(), 1);
        let finding = evaluation.findings[0];
        assert_eq!(finding.file_id, 3);
        assert_eq!(finding.rule_id, 7);
        assert_eq!(finding.owner_start, 10);
        assert_eq!(finding.owner_end, 100);
        assert_eq!(finding.observed, 2);
    }

    #[test]
    fn suppressed_owners_are_counted_but_not_reported() {
        let matches = [
            matched((10, 100), (20, 30)),
            matched((200, 300), (210, 220)),
        ];
        let evaluation = count(
            &matches,
            EvaluationOptions {
                file_id: 0,
                rule_id: 0,
                threshold: 0,
                max_findings: usize::MAX,
                profile: false,
                suppressed: &|owner_start| owner_start == 10,
            },
        )
        .expect("evaluation succeeds");

        assert_eq!(evaluation.finding_count, 1);
        assert_eq!(evaluation.suppressed_count, 1);
        assert_eq!(evaluation.findings[0].owner_start, 200);
    }

    #[test]
    fn a_suppression_at_the_anchor_suppresses_the_finding() {
        let matches = [
            matched((10, 100), (40, 50)),
            matched((10, 100), (20, 30)),
            matched((200, 300), (210, 220)),
            matched((200, 300), (240, 250)),
        ];
        let evaluation = count(
            &matches,
            EvaluationOptions {
                file_id: 0,
                rule_id: 0,
                threshold: 0,
                max_findings: usize::MAX,
                profile: false,
                // 20 is an anchor; 240 is a later match, which has no suppression location.
                suppressed: &|offset| matches!(offset, 20 | 240),
            },
        )
        .expect("evaluation succeeds");

        assert_eq!(evaluation.suppressed_count, 1);
        assert_eq!(evaluation.findings.len(), 1);
        assert_eq!(evaluation.findings[0].owner_start, 200);
    }

    #[test]
    fn a_file_owner_and_a_callable_with_the_same_range_stay_separate() {
        let mut file_owned = matched((0, 100), (0, 100));
        file_owned.owner.is_file = true;
        let evaluation = count(
            &[file_owned, matched((0, 100), (20, 30))],
            EvaluationOptions {
                file_id: 0,
                rule_id: 0,
                threshold: 0,
                max_findings: usize::MAX,
                profile: false,
                suppressed: &|_| false,
            },
        )
        .expect("evaluation succeeds");

        assert_eq!(evaluation.finding_count, 2);
        assert!(
            evaluation
                .findings
                .iter()
                .all(|finding| finding.observed == 1)
        );
    }

    #[test]
    fn anchor_selects_smallest_start_offset_with_smallest_end_tiebreak() {
        let matches = [
            matched((10, 100), (50, 60)),
            matched((10, 100), (20, 35)),
            matched((10, 100), (20, 28)),
            matched((10, 100), (20, 28)),
        ];
        let evaluation = count(
            &matches,
            EvaluationOptions {
                file_id: 0,
                rule_id: 0,
                threshold: 0,
                max_findings: usize::MAX,
                profile: false,
                suppressed: &|_| false,
            },
        )
        .expect("evaluation succeeds");

        assert_eq!(evaluation.findings.len(), 1);
        let finding = evaluation.findings[0];
        assert_eq!(finding.observed, 3);
        assert_eq!(finding.anchor_start, 20);
        assert_eq!(finding.anchor_end, 28);
    }
}
