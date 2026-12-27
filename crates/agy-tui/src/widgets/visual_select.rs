use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VisualRangeSelection {
    anchor_key: Option<String>,
}

impl VisualRangeSelection {
    pub fn new() -> Self {
        Self { anchor_key: None }
    }

    pub fn is_active(&self) -> bool {
        self.anchor_key.is_some()
    }

    pub fn anchor_key(&self) -> Option<&str> {
        self.anchor_key.as_deref()
    }

    pub fn enter(&mut self, anchor_key: impl Into<String>) {
        self.anchor_key = Some(anchor_key.into());
    }

    pub fn select_all(&mut self, first_key: impl Into<String>) {
        self.anchor_key = Some(first_key.into());
    }

    pub fn toggle(&mut self, anchor_key: impl Into<String>) -> bool {
        if self.anchor_key.is_some() {
            self.anchor_key = None;
            false
        } else {
            self.anchor_key = Some(anchor_key.into());
            true
        }
    }

    pub fn clear(&mut self) {
        self.anchor_key = None;
    }

    pub fn resolve_indices(&mut self, keys: &[String], cursor_index: usize) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        let Some(anchor) = self.anchor_key.as_deref() else {
            return out;
        };
        if keys.is_empty() {
            return out;
        }
        let clamped = cursor_index.min(keys.len() - 1);
        let Some(anchor_idx) = keys.iter().position(|k| k == anchor) else {
            self.anchor_key = Some(keys[clamped].clone());
            out.insert(clamped);
            return out;
        };
        let (lo, hi) = if anchor_idx <= clamped {
            (anchor_idx, clamped)
        } else {
            (clamped, anchor_idx)
        };
        for idx in lo..=hi {
            out.insert(idx);
        }
        out
    }

    pub fn resolve_items<'a, T, F>(
        &mut self,
        items: &'a [T],
        key_fn: F,
        cursor_index: usize,
    ) -> Vec<&'a T>
    where
        F: Fn(&T) -> String,
    {
        let keys: Vec<String> = items.iter().map(key_fn).collect();
        self.resolve_indices(&keys, cursor_index)
            .into_iter()
            .filter_map(|idx| items.get(idx))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_toggle_and_inclusive_range() {
        let keys: Vec<String> = ["a", "b", "c", "d"].into_iter().map(String::from).collect();
        let mut sel = VisualRangeSelection::new();
        assert!(!sel.is_active());
        assert!(sel.resolve_indices(&keys, 1).is_empty());

        assert!(sel.toggle("b"));
        assert_eq!(sel.anchor_key(), Some("b"));
        let forward = sel.resolve_indices(&keys, 3);
        assert_eq!(forward.into_iter().collect::<Vec<_>>(), vec![1, 2, 3]);

        let backward = sel.resolve_indices(&keys, 0);
        assert_eq!(backward.into_iter().collect::<Vec<_>>(), vec![0, 1]);

        assert!(!sel.toggle("b"));
        assert!(!sel.is_active());
    }

    #[test]
    fn vanished_anchor_reanchors_to_clamped_cursor() {
        let mut sel = VisualRangeSelection::new();
        sel.enter("deleted-session");

        let refreshed: Vec<String> = ["s1", "s2", "s3"].into_iter().map(String::from).collect();
        let indices = sel.resolve_indices(&refreshed, 99);
        assert_eq!(indices.into_iter().collect::<Vec<_>>(), vec![2]);
        assert_eq!(sel.anchor_key(), Some("s3"));

        let items = vec![("s1", 10), ("s2", 20), ("s3", 30)];
        let picked = sel.resolve_items(&items, |(k, _)| (*k).to_string(), 1);
        assert_eq!(picked, vec![&("s2", 20), &("s3", 30)]);
    }

    #[test]
    fn select_all_anchors_first_key_for_full_range() {
        let keys: Vec<String> = ["first", "mid", "last"]
            .into_iter()
            .map(String::from)
            .collect();
        let mut sel = VisualRangeSelection::new();
        sel.select_all(&keys[0]);
        assert!(sel.is_active());
        assert_eq!(sel.anchor_key(), Some("first"));
        let full = sel.resolve_indices(&keys, keys.len() - 1);
        assert_eq!(full.into_iter().collect::<Vec<_>>(), vec![0, 1, 2]);
    }
}
