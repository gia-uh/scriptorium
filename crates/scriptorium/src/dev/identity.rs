use std::{collections::BTreeMap, ops::RangeInclusive, path::PathBuf};

/// The lexicographically earliest sequence of matching line-index pairs.
fn matching_lines(old: &[&str], new: &[&str]) -> Vec<(usize, usize)> {
    let width = new.len() + 1;
    let mut lengths = vec![0u32; (old.len() + 1) * width];
    let index = |i, j| i * width + j;
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            lengths[index(i, j)] = if old[i] == new[j] {
                1 + lengths[index(i + 1, j + 1)]
            } else {
                lengths[index(i + 1, j)].max(lengths[index(i, j + 1)])
            };
        }
    }

    let mut matches = Vec::new();
    let mut remaining = lengths[0];
    let mut new_start = 0;
    for (i, line) in old.iter().enumerate() {
        if remaining == 0 {
            break;
        }
        // Check the whole row before advancing the old line. Skipping a
        // new line on every tied score would skip its earliest valid match
        // with a later old line.
        if let Some(j) = (new_start..new.len())
            .find(|&j| *line == new[j] && lengths[index(i + 1, j + 1)] == remaining - 1)
        {
            matches.push((i, j));
            remaining -= 1;
            new_start = j + 1;
        }
    }
    matches
}

/// Pair implicit blocks from one source occurrence and rendered kind.
/// Blocks are in source order, then DOM order, and lines are zero-based.
pub(super) fn implicit_pairs(
    lines: &[(usize, usize)],
    old: &[RangeInclusive<usize>],
    new: &[RangeInclusive<usize>],
) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let (mut first_old, mut first_new) = (0, 0);
    for &(old_line, new_line) in lines {
        while let (Some(i), Some(j)) = (
            containing_block(old, first_old, old_line),
            containing_block(new, first_new, new_line),
        ) {
            pairs.extend((first_old..i).zip(first_new..j));
            pairs.push((i, j));
            first_old = i + 1;
            first_new = j + 1;
        }
    }
    pairs.extend((first_old..old.len()).zip(first_new..new.len()));
    pairs
}

fn containing_block(blocks: &[RangeInclusive<usize>], first: usize, line: usize) -> Option<usize> {
    blocks[first..]
        .iter()
        .take_while(|span| *span.start() <= line)
        .position(|span| span.contains(&line))
        .map(|offset| first + offset)
}

pub(super) fn source_pairs(old: &str, new: &str) -> Vec<(usize, usize)> {
    if old == new {
        return old
            .split('\n')
            .enumerate()
            .map(|(index, _)| (index, index))
            .collect();
    }
    matching_lines(
        &old.split('\n').collect::<Vec<_>>(),
        &new.split('\n').collect::<Vec<_>>(),
    )
}

/// Nearest surviving old ordinal, with the preceding item winning ties.
pub(super) fn nearest(
    old_ordinal: usize,
    survivors: impl IntoIterator<Item = usize>,
) -> Option<usize> {
    survivors
        .into_iter()
        .min_by_key(|item| (item.abs_diff(old_ordinal), *item))
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct SourceKey {
    pub path: PathBuf,
    pub occurrence: usize,
}

#[derive(Clone, Debug)]
pub(super) struct BlockKey {
    pub source: SourceKey,
    pub span: RangeInclusive<usize>,
    pub explicit: Option<String>,
    pub kind: String,
}

pub(super) fn retain(
    old: &[Option<BlockKey>],
    new: &[Option<BlockKey>],
    old_text: &BTreeMap<SourceKey, String>,
    new_text: &BTreeMap<SourceKey, String>,
) -> BTreeMap<usize, usize> {
    type Groups<'a> =
        BTreeMap<(&'a SourceKey, &'a str, bool), Vec<(usize, &'a RangeInclusive<usize>)>>;
    fn groups(blocks: &[Option<BlockKey>]) -> Groups<'_> {
        let mut groups = Groups::new();
        for (index, key) in blocks
            .iter()
            .enumerate()
            .filter_map(|(index, key)| Some((index, key.as_ref()?)))
        {
            let category = key.explicit.as_deref().unwrap_or(&key.kind);
            groups
                .entry((&key.source, category, key.explicit.is_some()))
                .or_default()
                .push((index, &key.span));
        }
        groups
    }

    let before = groups(old);
    let after = groups(new);
    let mut matched = BTreeMap::new();
    let mut lines = BTreeMap::new();
    for ((source, kind, explicit), previous) in before {
        let Some(current) = after.get(&(source, kind, explicit)) else {
            continue;
        };
        if explicit {
            matched.extend(
                previous
                    .into_iter()
                    .zip(current.iter())
                    .map(|((old, _), (new, _))| (*new, old)),
            );
            continue;
        }
        let Some(old_text) = old_text.get(source) else {
            continue;
        };
        let Some(new_text) = new_text.get(source) else {
            continue;
        };
        let pairs = lines
            .entry(source)
            .or_insert_with(|| source_pairs(old_text, new_text));
        let old_spans: Vec<_> = previous.iter().map(|(_, span)| (*span).clone()).collect();
        let new_spans: Vec<_> = current.iter().map(|(_, span)| (*span).clone()).collect();
        for (old, new) in implicit_pairs(pairs, &old_spans, &new_spans) {
            matched.insert(current[new].0, previous[old].0);
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ties_preserve_the_earliest_old_index_then_new_index() {
        assert_eq!(source_pairs("a\nb", "b\na"), [(0, 1)]);
        assert_eq!(source_pairs("x\na", "y\na\na"), [(1, 1)]);
        assert_eq!(source_pairs("a\na\nb", "a\nb\na"), [(0, 0), (1, 2)]);
    }

    #[test]
    fn first_surviving_line_decides_which_split_piece_inherits() {
        let span = 0..=2;
        let spans = [span];
        let parts = [0..=0, 2..=3];
        let old = "Alpha\nBeta\nGamma";
        let new = "Alpha\n\nNew beta\nNew gamma";
        assert_eq!(
            implicit_pairs(&source_pairs(old, new), &spans, &parts),
            [(0, 0)]
        );
        assert_eq!(
            implicit_pairs(&source_pairs(new, old), &parts, &spans),
            [(0, 0)]
        );
        let new = "New alpha\n\nNew beta\nGamma";
        assert_eq!(
            implicit_pairs(&source_pairs(old, new), &spans, &parts),
            [(0, 1)]
        );
    }

    #[test]
    fn unchanged_middle_anchors_the_edited_paragraph_once() {
        let old = "Alpha\nBeta\nGamma\nDelta\nEpsilon";
        let new = "Sibling\n\nNew alpha\nBeta\nGamma\nDelta\nNew epsilon";
        let span = 0..=4;
        assert_eq!(
            implicit_pairs(&source_pairs(old, new), &[span], &[0..=0, 2..=6]),
            [(0, 1)]
        );
    }

    #[test]
    fn completely_rewritten_blocks_pair_by_ordinal_within_their_gap() {
        let old = "First\n\nBefore\n\nAfter\n\nLast";
        let new = "First\n\nBlue\n\nRed\n\nGreen\n\nLast";
        assert_eq!(
            implicit_pairs(
                &source_pairs(old, new),
                &[0..=0, 2..=2, 4..=4, 6..=6],
                &[0..=0, 2..=2, 4..=4, 6..=6, 8..=8],
            ),
            [(0, 0), (1, 1), (2, 2), (3, 4)]
        );
    }

    #[test]
    fn deletion_prefers_the_preceding_item_on_a_tie() {
        assert_eq!(nearest(3, [0, 4, 2, 6]), Some(2));
        assert_eq!(nearest(3, [0, 4]), Some(4));
        assert_eq!(nearest(3, []), None);
    }
}
