//! Copy-on-write message identities shared by checkpoints and UI projections.
//! Mutating a message replaces its identity; readers never observe partial edits.
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    ops::{Deref, DerefMut, Index, IndexMut},
    sync::Arc,
};

#[derive(Debug)]
pub struct Cell<T>(Arc<T>);
impl<T> Clone for Cell<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T> Deref for Cell<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T: Clone> DerefMut for Cell<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}
impl<T> Cell<T> {
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl<T: Serialize> Serialize for Cell<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

#[derive(Debug)]
pub struct History<T>(Vec<Cell<T>>);
impl<T> Default for History<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
impl<T> Clone for History<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T> From<Vec<T>> for History<T> {
    fn from(values: Vec<T>) -> Self {
        values.into_iter().collect()
    }
}
impl<T> FromIterator<T> for History<T> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        Self(values.into_iter().map(|v| Cell(Arc::new(v))).collect())
    }
}
impl<T> Extend<T> for History<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, values: I) {
        self.0.extend(values.into_iter().map(|v| Cell(Arc::new(v))));
    }
}
impl<T: Serialize> Serialize for History<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}
impl<'de, T: Deserialize<'de>> Deserialize<'de> for History<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Vec::<T>::deserialize(d)?.into())
    }
}
impl<T> Deref for History<T> {
    type Target = [Cell<T>];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl<T> History<T> {
    pub fn push(&mut self, value: T) {
        self.0.push(Cell(Arc::new(value)));
    }
    pub fn insert(&mut self, index: usize, value: T) {
        self.0.insert(index, Cell(Arc::new(value)));
    }
    pub fn truncate(&mut self, len: usize) {
        self.0.truncate(len);
    }
    pub fn clear(&mut self) {
        self.0.clear();
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator {
        self.0.iter().map(|v| &**v)
    }
    pub fn cells(&self) -> &[Cell<T>] {
        &self.0
    }
    pub fn into_unique(self) -> impl Iterator<Item = anyhow::Result<T>> {
        self.0.into_iter().map(|cell| {
            Arc::try_unwrap(cell.0)
                .map_err(|_| anyhow::anyhow!("Cannot consume shared encoded history"))
        })
    }
    pub fn get(&self, index: usize) -> Option<&T> {
        self.0.get(index).map(|v| &**v)
    }
    pub fn last(&self) -> Option<&T> {
        self.0.last().map(|v| &**v)
    }
    pub fn first(&self) -> Option<&T> {
        self.0.first().map(|v| &**v)
    }
}
impl<T: Clone> History<T> {
    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut T> {
        self.0.iter_mut().map(|v| &mut **v)
    }
    pub fn last_mut(&mut self) -> Option<&mut T> {
        self.0.last_mut().map(|v| &mut **v)
    }
    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        self.0.get_mut(index).map(|v| &mut **v)
    }
    pub fn pop(&mut self) -> Option<T> {
        self.0.pop().map(|v| Arc::unwrap_or_clone(v.0))
    }
}
impl<T> Index<usize> for History<T> {
    type Output = T;
    fn index(&self, i: usize) -> &T {
        &self.0[i]
    }
}
impl<T: Clone> IndexMut<usize> for History<T> {
    fn index_mut(&mut self, i: usize) -> &mut T {
        &mut self.0[i]
    }
}
macro_rules! range_index { ($($r:ty),*) => { $(impl<T> Index<$r> for History<T> { type Output=[Cell<T>]; fn index(&self,i:$r)->&Self::Output { &self.0[i] } })* }; }
range_index!(
    std::ops::Range<usize>,
    std::ops::RangeFrom<usize>,
    std::ops::RangeTo<usize>,
    std::ops::RangeFull,
    std::ops::RangeInclusive<usize>,
    std::ops::RangeToInclusive<usize>
);
impl<T: Clone> IntoIterator for History<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0
            .into_iter()
            .map(|v| Arc::unwrap_or_clone(v.0))
            .collect::<Vec<_>>()
            .into_iter()
    }
}
impl<'a, T> IntoIterator for &'a History<T> {
    type Item = &'a T;
    type IntoIter = std::iter::Map<std::slice::Iter<'a, Cell<T>>, fn(&'a Cell<T>) -> &'a T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(|v| &**v)
    }
}
impl<'a, T: Clone> IntoIterator for &'a mut History<T> {
    type Item = &'a mut T;
    type IntoIter =
        std::iter::Map<std::slice::IterMut<'a, Cell<T>>, fn(&'a mut Cell<T>) -> &'a mut T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut().map(|v| &mut **v)
    }
}
