// Standalone std-only projection kernel for independently compiled function packs.
// Invalid factors fail closed by returning an empty projection.

pub const MAX_FACTOR: i64 = 1_000;

fn project_row<'a>(
    rows: impl Iterator<Item = (i64, i64, &'a [i64])>,
    threshold: i64,
    tag: i64,
    limit: usize,
    descending: bool,
    factor: i64,
) -> Vec<[i64; 3]> {
    let mut matched: Vec<(i64, i64, i64, usize)> = Vec::new();
    for (id, score, tags) in rows {
        if score < threshold || !tags.contains(&tag) {
            continue;
        }
        let Some(scaled) = score.checked_mul(factor) else {
            continue;
        };
        matched.push((id, score, scaled, tags.len()));
    }
    if descending {
        matched.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    } else {
        matched.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    }
    matched
        .into_iter()
        .take(limit)
        .map(|(id, _, scaled, count)| [id, scaled, count as i64])
        .collect()
}

pub fn project<'a>(
    rows: impl Iterator<Item = (i64, i64, &'a [i64])>,
    threshold: i64,
    tag: i64,
    limit: usize,
    descending: bool,
    factor: i64,
) -> Vec<[i64; 3]> {
    if !(-MAX_FACTOR..=MAX_FACTOR).contains(&factor) {
        return Vec::new();
    }
    project_row(rows, threshold, tag, limit, descending, factor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_threshold_inclusive_and_tag_membership() {
        let rows: Vec<(i64, i64, Vec<i64>)> = vec![
            (1, 5, vec![7]),
            (2, 10, vec![7, 8]),
            (3, 10, vec![8]),
            (4, 4, vec![7]),
            (5, 10, vec![]),
            (6, 10, vec![7, 7]),
        ];
        let out = project(
            rows.iter().map(|(id, score, tags)| (*id, *score, tags.as_slice())),
            10,
            7,
            10,
            false,
            1,
        );
        assert_eq!(out, vec![[2, 10, 2], [6, 10, 2]]);
    }

    #[test]
    fn ascending_sorts_score_then_id() {
        let rows: Vec<(i64, i64, Vec<i64>)> = vec![
            (9, 3, vec![1]),
            (4, 1, vec![1]),
            (2, 3, vec![1]),
            (7, 2, vec![1]),
            (1, 1, vec![1]),
        ];
        let out = project(
            rows.iter().map(|(id, score, tags)| (*id, *score, tags.as_slice())),
            i64::MIN,
            1,
            10,
            false,
            1,
        );
        assert_eq!(
            out,
            vec![[1, 1, 1], [4, 1, 1], [7, 2, 1], [2, 3, 1], [9, 3, 1]]
        );
    }

    #[test]
    fn descending_sorts_score_then_id_ascending() {
        let rows: Vec<(i64, i64, Vec<i64>)> = vec![
            (9, 3, vec![1]),
            (4, 1, vec![1]),
            (2, 3, vec![1]),
            (7, 2, vec![1]),
            (1, 1, vec![1]),
        ];
        let out = project(
            rows.iter().map(|(id, score, tags)| (*id, *score, tags.as_slice())),
            i64::MIN,
            1,
            10,
            true,
            1,
        );
        assert_eq!(
            out,
            vec![[2, 3, 1], [9, 3, 1], [7, 2, 1], [1, 1, 1], [4, 1, 1]]
        );
    }

    #[test]
    fn limit_takes_first_rows_after_sorting() {
        let rows: Vec<(i64, i64, Vec<i64>)> = vec![
            (1, 1, vec![1]),
            (2, 5, vec![1]),
            (3, 3, vec![1]),
            (4, 5, vec![1]),
        ];
        let iter = || rows.iter().map(|(id, score, tags)| (*id, *score, tags.as_slice()));
        assert_eq!(
            project(iter(), 0, 1, 2, true, 2),
            vec![[2, 10, 1], [4, 10, 1]]
        );
        assert_eq!(
            project(iter(), 0, 1, 2, false, 2),
            vec![[1, 2, 1], [3, 6, 1]]
        );
        assert_eq!(project(iter(), 0, 1, 0, true, 2), Vec::<[i64; 3]>::new());
        assert_eq!(project(iter(), 0, 1, 100, true, 2).len(), 4);
    }

    #[test]
    fn factor_scales_score_safely_and_keeps_tag_count() {
        let rows: Vec<(i64, i64, Vec<i64>)> = vec![
            (1, 1_000_000, vec![0]),
            (2, -1_000_000, vec![0]),
            (3, 0, vec![0, 0, 0]),
        ];
        let iter = || rows.iter().map(|(id, score, tags)| (*id, *score, tags.as_slice()));
        assert_eq!(
            project(iter(), -1_000_000, 0, 10, true, 1_000),
            vec![[1, 1_000_000_000, 1], [3, 0, 3], [2, -1_000_000_000, 1]]
        );
        assert_eq!(
            project(iter(), -1_000_000, 0, 10, false, -1_000),
            vec![[2, 1_000_000_000, 1], [3, 0, 3], [1, -1_000_000_000, 1]]
        );
        assert_eq!(
            project(iter(), -1_000_000, 0, 10, true, 0),
            vec![[1, 0, 1], [3, 0, 3], [2, 0, 1]]
        );
    }

    #[test]
    fn factor_out_of_range_fails_closed() {
        let rows: Vec<(i64, i64, Vec<i64>)> = vec![(1, 2, vec![1])];
        let iter = || rows.iter().map(|(id, score, tags)| (*id, *score, tags.as_slice()));
        assert_eq!(project(iter(), 0, 1, 10, true, 1_001), Vec::<[i64; 3]>::new());
        assert_eq!(project(iter(), 0, 1, 10, true, -1_001), Vec::<[i64; 3]>::new());
        assert_eq!(project(iter(), 0, 1, 10, true, i64::MAX), Vec::<[i64; 3]>::new());
        assert_eq!(project(iter(), 0, 1, 10, true, i64::MIN), Vec::<[i64; 3]>::new());
    }

    #[test]
    fn empty_input_and_no_matches_return_empty() {
        let empty: Vec<(i64, i64, Vec<i64>)> = Vec::new();
        assert_eq!(
            project(
                empty.iter().map(|(id, score, tags)| (*id, *score, tags.as_slice())),
                0,
                1,
                10,
                true,
                1
            ),
            Vec::<[i64; 3]>::new()
        );
        let rows: Vec<(i64, i64, Vec<i64>)> = vec![(1, 5, vec![1])];
        let iter = || rows.iter().map(|(id, score, tags)| (*id, *score, tags.as_slice()));
        assert_eq!(project(iter(), 6, 1, 10, true, 1), Vec::<[i64; 3]>::new());
        assert_eq!(project(iter(), 0, 2, 10, true, 1), Vec::<[i64; 3]>::new());
    }
}
