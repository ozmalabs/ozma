// Standalone std-only record store for independently compiled function packs.
// Invalid operations fail closed: they leave the store unchanged and never panic.

use std::collections::BTreeMap;

pub const MAX_ID: i64 = 1_000_000;
pub const MAX_SCORE: i64 = 1_000_000;
pub const MAX_TAG: i64 = 1_000;
pub const MAX_TAGS: usize = 16;
pub const MAX_LIVE: usize = 4_096;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    score: i64,
    tags: Vec<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct Store {
    records: BTreeMap<i64, Record>,
}

fn valid_id(id: i64) -> bool {
    (0..=MAX_ID).contains(&id)
}

fn valid_score(score: i64) -> bool {
    (-MAX_SCORE..=MAX_SCORE).contains(&score)
}

fn valid_tags(tags: &[i64]) -> bool {
    tags.len() <= MAX_TAGS && tags.iter().all(|tag| (0..=MAX_TAG).contains(tag))
}

impl Store {
    pub fn new() -> Self {
        Self {
            records: BTreeMap::new(),
        }
    }

    pub fn put(&mut self, id: i64, score: i64, tags: Vec<i64>) -> bool {
        if !valid_id(id) || !valid_score(score) || !valid_tags(&tags) {
            return false;
        }
        if !self.records.contains_key(&id) && self.records.len() >= MAX_LIVE {
            return false;
        }
        self.records.insert(id, Record { score, tags });
        true
    }

    pub fn remove(&mut self, id: i64) {
        if !valid_id(id) {
            return;
        }
        self.records.remove(&id);
    }

    pub fn rows(&self) -> impl Iterator<Item = (i64, i64, &[i64])> + '_ {
        self.records
            .iter()
            .map(|(&id, record)| (id, record.score, record.tags.as_slice()))
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(store: &Store) -> Vec<(i64, i64, Vec<i64>)> {
        store
            .rows()
            .map(|(id, score, tags)| (id, score, tags.to_vec()))
            .collect()
    }

    #[test]
    fn new_store_is_empty() {
        let store = Store::new();
        assert_eq!(store.len(), 0);
        assert_eq!(collect(&store), Vec::new());
    }

    #[test]
    fn put_rows_are_ordered_by_id() {
        let mut store = Store::new();
        store.put(7, -5, vec![1, 2]);
        store.put(2, 10, vec![]);
        store.put(5, 0, vec![1000]);
        assert_eq!(store.len(), 3);
        assert_eq!(
            collect(&store),
            vec![(2, 10, vec![]), (5, 0, vec![1000]), (7, -5, vec![1, 2]),]
        );
    }

    #[test]
    fn put_overwrites_existing_record() {
        let mut store = Store::new();
        store.put(3, 1, vec![1]);
        store.put(3, 2, vec![2, 3]);
        assert_eq!(store.len(), 1);
        assert_eq!(collect(&store), vec![(3, 2, vec![2, 3])]);
    }

    #[test]
    fn boundary_ids_accepted_and_out_of_range_rejected() {
        let mut store = Store::new();
        store.put(0, 0, vec![0]);
        store.put(MAX_ID, 0, vec![MAX_TAG]);
        store.put(-1, 0, vec![0]);
        store.put(MAX_ID + 1, 0, vec![0]);
        store.put(i64::MIN, 0, vec![0]);
        store.put(i64::MAX, 0, vec![0]);
        assert_eq!(
            collect(&store),
            vec![(0, 0, vec![0]), (MAX_ID, 0, vec![MAX_TAG])]
        );
    }

    #[test]
    fn boundary_scores_accepted_and_out_of_range_rejected() {
        let mut store = Store::new();
        store.put(1, -MAX_SCORE, vec![]);
        store.put(2, MAX_SCORE, vec![]);
        store.put(3, MAX_SCORE + 1, vec![]);
        store.put(4, -MAX_SCORE - 1, vec![]);
        assert_eq!(store.len(), 2);
        assert_eq!(
            collect(&store),
            vec![(1, -MAX_SCORE, vec![]), (2, MAX_SCORE, vec![])]
        );
    }

    #[test]
    fn tags_bounds_and_length_enforced() {
        let mut store = Store::new();
        store.put(1, 0, vec![0, MAX_TAG]);
        store.put(2, 0, vec![0; MAX_TAGS]);
        store.put(3, 0, vec![-1]);
        store.put(4, 0, vec![MAX_TAG + 1]);
        store.put(5, 0, vec![0; MAX_TAGS + 1]);
        assert_eq!(store.len(), 2);
        assert!(store.rows().all(|(id, _, _)| id == 1 || id == 2));
    }

    #[test]
    fn invalid_put_preserves_existing_record() {
        let mut store = Store::new();
        store.put(8, 42, vec![5]);
        store.put(8, MAX_SCORE + 1, vec![6]);
        store.put(8, 43, vec![1001]);
        store.put(8, 44, vec![0; MAX_TAGS + 1]);
        assert_eq!(collect(&store), vec![(8, 42, vec![5])]);
    }

    #[test]
    fn remove_only_removes_valid_existing_ids() {
        let mut store = Store::new();
        store.put(0, 1, vec![1]);
        store.put(5, 2, vec![2]);
        store.put(MAX_ID, 3, vec![3]);
        store.remove(-1);
        store.remove(MAX_ID + 1);
        store.remove(6);
        assert_eq!(store.len(), 3);
        store.remove(5);
        assert_eq!(store.len(), 2);
        assert_eq!(collect(&store), vec![(0, 1, vec![1]), (MAX_ID, 3, vec![3])]);
        store.remove(5);
        assert_eq!(store.len(), 2);
        store.remove(0);
        store.remove(MAX_ID);
        assert_eq!(store.len(), 0);
        assert_eq!(collect(&store), Vec::new());
    }

    #[test]
    fn max_live_capacity_fails_closed() {
        let mut store = Store::new();
        for id in 0..MAX_LIVE as i64 {
            store.put(id, id % 101, vec![id % 1001]);
        }
        assert_eq!(store.len(), MAX_LIVE);

        // New ids beyond capacity are rejected.
        store.put(MAX_LIVE as i64, 1, vec![1]);
        store.put(MAX_ID, 1, vec![1]);
        assert_eq!(store.len(), MAX_LIVE);

        // Existing records can still be updated at capacity.
        store.put(10, 777, vec![9]);
        assert_eq!(store.len(), MAX_LIVE);
        let row = store.rows().find(|(id, _, _)| *id == 10).unwrap();
        assert_eq!((row.1, row.2), (777, &[9][..]));

        // Removing a live row frees exactly one slot.
        store.remove(20);
        assert_eq!(store.len(), MAX_LIVE - 1);
        store.put(MAX_LIVE as i64, 1, vec![1]);
        assert_eq!(store.len(), MAX_LIVE);
        store.put(MAX_ID, 1, vec![1]);
        assert_eq!(store.len(), MAX_LIVE);
    }

    #[test]
    fn invalid_put_does_not_consume_capacity() {
        let mut store = Store::new();
        for id in 0..MAX_LIVE as i64 {
            store.put(id, 0, vec![]);
        }
        store.remove(0);
        store.put(MAX_ID + 1, 0, vec![]);
        store.put(MAX_LIVE as i64, MAX_SCORE + 1, vec![]);
        store.put(MAX_LIVE as i64, 0, vec![MAX_TAG + 1]);
        assert_eq!(store.len(), MAX_LIVE - 1);
        store.put(MAX_LIVE as i64, 0, vec![]);
        assert_eq!(store.len(), MAX_LIVE);
    }

    #[test]
    fn rows_len_matches_len_after_mixed_operations() {
        let mut store = Store::new();
        for id in (0..100).step_by(3) {
            store.put(id, id, vec![id]);
        }
        for id in (0..100).step_by(2) {
            store.remove(id);
        }
        assert_eq!(store.rows().count(), store.len());
        let ids: Vec<i64> = store.rows().map(|(id, _, _)| id).collect();
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn default_store_is_empty() {
        let store = Store::default();
        assert_eq!(store.len(), 0);
        assert_eq!(store.rows().count(), 0);
    }
}
