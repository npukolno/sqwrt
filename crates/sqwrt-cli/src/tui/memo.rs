//! A value kept until what it was made from changes, for what the frames
//! and the keys ask for again and again.

use std::cell::RefCell;

/// The last value made and the key it was made for: asked again with the
/// same key, it answers without making it anew. The key has to name all
/// that the value is made from, or the answer goes stale. Boxed, so that
/// what keeps one stays small while it holds nothing.
pub struct Memo<K, V>(RefCell<Option<Box<(K, V)>>>);

impl<K, V> Default for Memo<K, V> {
    fn default() -> Self {
        Self(RefCell::new(None))
    }
}

impl<K: PartialEq, V: Clone> Memo<K, V> {
    pub fn get(&self, key: K, make: impl FnOnce() -> V) -> V {
        if let Some(kept) = &*self.0.borrow()
            && kept.0 == key
        {
            return kept.1.clone();
        }
        let v = make();
        *self.0.borrow_mut() = Some(Box::new((key, v.clone())));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_the_value_again_only_for_another_key() {
        let memo = Memo::default();
        let made = std::cell::Cell::new(0);
        let make = |v: u32| {
            made.set(made.get() + 1);
            v
        };
        assert_eq!(memo.get(1, || make(10)), 10);
        assert_eq!(memo.get(1, || make(20)), 10, "the same key keeps the value");
        assert_eq!(memo.get(2, || make(30)), 30);
        assert_eq!(made.get(), 2);
    }
}
