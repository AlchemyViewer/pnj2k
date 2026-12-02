//! A list that holds its first two items in place.

use std::fmt;
use std::ops::{Deref, DerefMut};

/// A list that holds its first two items in place, and storage of its own
/// only once it has three: what a parse records of a codestream that has
/// no more takes no allocation, as a texture's one tile, its tile-part and
/// its comment, or the two warnings of a prefix of it, that its tile-part
/// claims more bytes than the data holds and that the data ends before the
/// codestream does.
#[derive(Clone)]
pub(crate) struct Few<T> {
    /// The item while there is one and no more.
    one: Option<T>,
    /// The items while there are two and no more.
    two: Option<[T; 2]>,
    /// Every item, once there have been three; empty while `one` or `two`
    /// holds them.
    all: Vec<T>,
}

impl<T> Default for Few<T> {
    fn default() -> Self {
        Self {
            one: None,
            two: None,
            all: Vec::new(),
        }
    }
}

impl<T> Few<T> {
    /// Adds `item` at the end.
    pub(crate) fn push(&mut self, item: T) {
        if let Some([a, b]) = self.two.take() {
            self.all.reserve(4);
            self.all.extend([a, b, item]);
        } else if let Some(a) = self.one.take() {
            self.two = Some([a, item]);
        } else if self.all.is_empty() {
            self.one = Some(item);
        } else {
            self.all.push(item);
        }
    }

    /// Takes the last item off.
    pub(crate) fn pop(&mut self) -> Option<T> {
        if let Some(a) = self.one.take() {
            return Some(a);
        }
        if let Some([a, b]) = self.two.take() {
            self.one = Some(a);
            return Some(b);
        }
        self.all.pop()
    }

    /// Keeps the first `len` items.
    pub(crate) fn truncate(&mut self, len: usize) {
        match len {
            0 => {
                self.one = None;
                self.two = None;
            }
            1 => {
                if let Some([a, _]) = self.two.take() {
                    self.one = Some(a);
                }
            }
            _ => {}
        }
        self.all.truncate(len);
    }

    /// Makes the list `n` items long, adding those `f` makes at the end.
    pub(crate) fn resize_with(&mut self, n: usize, mut f: impl FnMut() -> T) {
        if n <= 2 {
            self.truncate(n);
            while self.len() < n {
                self.push(f());
            }
        } else {
            let mut all = std::mem::take(self).into_vec();
            all.resize_with(n, f);
            self.all = all;
        }
    }

    /// The items, in a vector.
    pub(crate) fn into_vec(self) -> Vec<T> {
        match (self.one, self.two) {
            (Some(a), _) => vec![a],
            (_, Some(two)) => Vec::from(two),
            _ => self.all,
        }
    }
}

/// The items of a vector, held in it.
impl<T> From<Vec<T>> for Few<T> {
    fn from(all: Vec<T>) -> Self {
        Self {
            one: None,
            two: None,
            all,
        }
    }
}

impl<T> Deref for Few<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        match (&self.one, &self.two) {
            (Some(a), _) => std::slice::from_ref(a),
            (_, Some(two)) => two,
            _ => &self.all,
        }
    }
}

impl<T> DerefMut for Few<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        if let Some(a) = &mut self.one {
            return std::slice::from_mut(a);
        }
        if let Some(two) = &mut self.two {
            return two;
        }
        &mut self.all
    }
}

impl<'a, T> IntoIterator for &'a Few<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Shown as the list of its items, wherever it holds them.
impl<T: fmt::Debug> fmt::Debug for Few<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// Lists of the same items are equal wherever they hold them.
impl<T: PartialEq> PartialEq for Few<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Eq> Eq for Few<T> {}

impl<T: PartialEq, const N: usize> PartialEq<[T; N]> for Few<T> {
    fn eq(&self, other: &[T; N]) -> bool {
        **self == other[..]
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::Few;

    proptest! {
        /// Pushes, pops, truncations and resizes leave the items a
        /// vector's would, and it shows them as a vector does.
        #[test]
        fn a_few_holds_what_a_vector_holds(
            ops in prop::collection::vec((0u8..4, 0u8..8), 0..24),
            cut in 0usize..4,
        ) {
            let (mut few, mut vec) = (Few::default(), Vec::new());
            for (op, n) in ops {
                match op {
                    0 => {
                        few.push(n);
                        vec.push(n);
                    }
                    1 => {
                        let len = vec.len().min(cut);
                        few.truncate(len);
                        vec.truncate(len);
                    }
                    2 => prop_assert_eq!(few.pop(), vec.pop()),
                    _ => {
                        let len = usize::from(n % 5);
                        few.resize_with(len, || n);
                        vec.resize_with(len, || n);
                    }
                }
                prop_assert_eq!(&*few, &*vec);
                prop_assert_eq!(format!("{few:?}"), format!("{vec:?}"));
            }
            prop_assert_eq!(few.into_vec(), vec);
        }
    }

    #[test]
    fn two_items_take_no_storage() {
        let mut few = Few::default();
        few.push(7u32);
        assert_eq!(few, [7]);
        few.push(9);
        assert_eq!(few, [7, 9]);
        assert_eq!(few.all.capacity(), 0);
        few.push(11);
        assert_eq!(few, [7, 9, 11]);
        few[2] = 12;
        few.truncate(2);
        let mut two = Few::default();
        two.push(7);
        two.push(9);
        assert_eq!(few, two);
    }
}
