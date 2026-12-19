//! Storage that the crate fills but does not allocate: the layout service makes it, with the room
//! that it is asked for (see [`Jagged::reserve`]), and the crate only ever writes into that room.

/// Lists of `T`, one after the other in one buffer: a list is a range of it. This is what the
/// crate has instead of a `Vec` of `Vec`s.
#[derive(Debug, Clone, PartialEq)]
pub struct Jagged<T> {
    items: Vec<T>,
    /// The end of every list in `items`; a list starts where the one before it ends.
    ends: Vec<u32>,
}

impl<T> Default for Jagged<T> {
    fn default() -> Self {
        Jagged {
            items: Vec::new(),
            ends: Vec::new(),
        }
    }
}

impl<T> Jagged<T> {
    /// Removes the lists, and keeps the room.
    pub fn clear(&mut self) {
        self.items.clear();
        self.ends.clear();
    }

    /// Makes room for `lists` lists of `items` items in all, if there is less. This allocates: it
    /// is for the service, not for the crate.
    pub fn reserve(&mut self, lists: usize, items: usize) {
        self.ends.reserve(lists.saturating_sub(self.ends.len()));
        self.items.reserve(items.saturating_sub(self.items.len()));
    }

    /// Whether the room holds `lists` lists of `items` items in all.
    pub fn holds(&self, lists: usize, items: usize) -> bool {
        self.ends.capacity() >= lists && self.items.capacity() >= items
    }

    /// The number of lists.
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// The list `index`.
    pub fn get(&self, index: usize) -> &[T] {
        let start = if index == 0 {
            0
        } else {
            self.ends[index - 1] as usize
        };
        &self.items[start..self.ends[index] as usize]
    }

    pub fn iter(&self) -> impl Iterator<Item = &[T]> + '_ {
        (0..self.len()).map(|index| self.get(index))
    }

    /// The items that were pushed since the last list was ended: the list that is being made.
    pub(crate) fn open_list(&mut self) -> &mut [T] {
        let start = self.ends.last().map_or(0, |&end| end as usize);
        &mut self.items[start..]
    }

    /// Adds an item to the list that is being made. The room must have been checked
    /// ([`holds`](Self::holds)): the crate does not allocate.
    pub(crate) fn push(&mut self, item: T) {
        assert!(
            self.items.len() < self.items.capacity(),
            "no room was reserved for the item"
        );
        self.items.push(item);
    }

    /// Ends the list that is being made.
    pub(crate) fn end_list(&mut self) {
        assert!(
            self.ends.len() < self.ends.capacity(),
            "no room was reserved for the list"
        );
        self.ends.push(self.items.len() as u32);
    }

    /// Like [`push`](Self::push), for storage that grows as it needs to and is kept: it allocates
    /// until it has the room that the work needs.
    pub(crate) fn push_growing(&mut self, item: T) {
        self.items.push(item);
    }

    /// Like [`end_list`](Self::end_list), for storage that grows.
    pub(crate) fn end_list_growing(&mut self) {
        self.ends.push(self.items.len() as u32);
    }
}

/// Makes `buffer` `len` long, filled with `value`, in the room that it has. `None` if the room is
/// too small; the buffer is then empty.
pub(crate) fn fill<T: Clone>(buffer: &mut Vec<T>, len: usize, value: T) -> Option<()> {
    buffer.clear();
    if buffer.capacity() < len {
        return None;
    }
    buffer.resize(len, value);
    Some(())
}

/// Makes room for `len` items in `buffer`, if it has less. This allocates: it is for the service.
pub(crate) fn reserve<T>(buffer: &mut Vec<T>, len: usize) {
    buffer.clear();
    buffer.reserve_exact(len);
}

/// The end of a chain, and a chain that has no cells.
const NO_CELL: u32 = u32::MAX;

/// Lists that grow from each other and share what they have in common: every list is a chain of
/// cells from its last item back to its first, and a list that is made from another by adding
/// items shares the cells of that other. Making a list from another costs nothing, and a list is
/// a [`Chain`], a few numbers that are `Copy`.
///
/// The cells are not freed one by one: the lists are given up all at once ([`clear`](Self::clear)).
#[derive(Debug, Clone)]
pub(crate) struct Chains<T> {
    cells: Vec<Link<T>>,
}

#[derive(Debug, Clone, Copy)]
struct Link<T> {
    item: T,
    previous: u32,
}

/// A list in [`Chains`]: its first and its last cell, and its length.
pub(crate) struct Chain<T> {
    first: u32,
    last: u32,
    len: u32,
    of: std::marker::PhantomData<fn() -> T>,
}

impl<T> Clone for Chain<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Chain<T> {}

impl<T> Default for Chain<T> {
    fn default() -> Self {
        Chain {
            first: NO_CELL,
            last: NO_CELL,
            len: 0,
            of: std::marker::PhantomData,
        }
    }
}

impl<T> std::fmt::Debug for Chain<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Chain({} items, cells {}..={})",
            self.len, self.first, self.last
        )
    }
}

impl<T> Chain<T> {
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl<T> Default for Chains<T> {
    fn default() -> Self {
        Chains { cells: Vec::new() }
    }
}

impl<T: Copy> Chains<T> {
    /// Gives up all the lists, and keeps the room.
    pub(crate) fn clear(&mut self) {
        self.cells.clear();
    }

    /// Adds `item` at the end of the list `chain`. The lists that `chain` was made from keep their
    /// items.
    pub(crate) fn push(&mut self, chain: &mut Chain<T>, item: T) {
        let cell = self.cells.len() as u32;
        self.cells.push(Link {
            item,
            previous: chain.last,
        });
        if chain.first == NO_CELL {
            chain.first = cell;
        }
        chain.last = cell;
        chain.len += 1;
    }

    pub(crate) fn first(&self, chain: Chain<T>) -> Option<T> {
        (chain.first != NO_CELL).then(|| self.cells[chain.first as usize].item)
    }

    /// The items of the list from the last to the first.
    pub(crate) fn rev(&self, chain: Chain<T>) -> impl Iterator<Item = T> + '_ {
        let mut cell = chain.last;
        std::iter::from_fn(move || {
            let link = self.cells.get(cell as usize)?;
            cell = link.previous;
            Some(link.item)
        })
    }

    /// Appends the items of the list to `out`, in their order.
    pub(crate) fn extend_into(&self, chain: Chain<T>, out: &mut Vec<T>) {
        let start = out.len();
        out.extend(self.rev(chain));
        out[start..].reverse();
    }

    /// Whether two lists have the same items.
    pub(crate) fn equal(&self, a: Chain<T>, b: Chain<T>) -> bool
    where
        T: PartialEq,
    {
        if a.len != b.len {
            return false;
        }
        let (mut left, mut right) = (a.last, b.last);
        // (where the two reach the same cell, the rest is the same)
        while left != right {
            let (l, r) = (&self.cells[left as usize], &self.cells[right as usize]);
            if l.item != r.item {
                return false;
            }
            (left, right) = (l.previous, r.previous);
        }
        true
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn chains_that_grow_from_one_another_keep_their_items() {
        let mut chains = Chains::default();
        let mut base = Chain::default();
        chains.push(&mut base, 1);
        chains.push(&mut base, 2);
        let (mut left, mut right) = (base, base);
        chains.push(&mut left, 3);
        chains.push(&mut right, 4);
        let items = |chain| {
            let mut out = vec![];
            chains.extend_into(chain, &mut out);
            out
        };
        assert_eq!(
            (items(base), items(left), items(right)),
            (vec![1, 2], vec![1, 2, 3], vec![1, 2, 4])
        );
        assert_eq!(chains.first(right), Some(1));
        assert_eq!(chains.first(Chain::default()), None);
        assert!(!chains.equal(left, right) && chains.equal(base, base));
        // (the same items in cells of their own)
        let mut other = Chain::default();
        for item in [1, 2, 3] {
            chains.push(&mut other, item);
        }
        assert!(chains.equal(left, other));
    }
}

/// Lists that are numbered: equal lists have the same number, and the empty list is 0. The
/// lists are one after the other in one buffer ([`Jagged`]), and a table finds the number of a
/// list by its items. The room is kept when the lists are given up ([`clear`](Self::clear)).
#[derive(Debug, Clone)]
pub(crate) struct Numbered<T> {
    lists: Jagged<T>,
    numbers: hashbrown::HashTable<u32>,
}

impl<T> Default for Numbered<T> {
    fn default() -> Self {
        Numbered {
            lists: Jagged::default(),
            numbers: hashbrown::HashTable::new(),
        }
    }
}

impl<T: Copy + Eq + std::hash::Hash> Numbered<T> {
    /// Gives up the lists but the empty one.
    pub(crate) fn clear(&mut self) {
        self.lists.clear();
        self.numbers.clear();
        self.lists.end_list_growing();
    }

    /// The number of the list of `items`, which is numbered if it is not yet.
    pub(crate) fn number(&mut self, items: &[T]) -> u32 {
        if items.is_empty() {
            return 0;
        }
        let Numbered { lists, numbers } = self;
        let hash =
            |items: &[T]| std::hash::BuildHasher::hash_one(&rustc_hash::FxBuildHasher, items);
        if let Some(&number) =
            numbers.find(hash(items), |&number| lists.get(number as usize) == items)
        {
            return number;
        }
        let number = lists.len() as u32;
        for &item in items {
            lists.push_growing(item);
        }
        lists.end_list_growing();
        numbers.insert_unique(hash(items), number, |&number| {
            hash(lists.get(number as usize))
        });
        number
    }

    pub(crate) fn get(&self, number: u32) -> &[T] {
        self.lists.get(number as usize)
    }
}
