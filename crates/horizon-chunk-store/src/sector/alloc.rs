//! Free space of one region file, in allocation units: free runs by start and by length,
//! and the end of the used part of the file.
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub struct Alloc {
    by_start: BTreeMap<u32, u32>,
    by_len: BTreeSet<(u32, u32)>,
    /// First unit after the last used one. Everything from here on is free.
    pub end: u32,
}

impl Alloc {
    /// Free space of a file whose units below `first` are the header and whose
    /// `used` extents `(start, units)` hold data. Overlapping extents are tolerated.
    pub fn from_used(first: u32, mut used: Vec<(u32, u32)>) -> Self {
        used.sort_unstable();
        let mut alloc = Alloc {
            end: first,
            ..Self::default()
        };
        for (start, units) in used {
            if start > alloc.end {
                alloc.insert(alloc.end, start - alloc.end);
            }
            alloc.end = alloc.end.max(start + units);
        }
        alloc
    }

    fn insert(&mut self, start: u32, len: u32) {
        self.by_start.insert(start, len);
        self.by_len.insert((len, start));
    }
    fn remove(&mut self, start: u32, len: u32) {
        self.by_start.remove(&start);
        self.by_len.remove(&(len, start));
    }

    /// The smallest free run of at least `units`, not counting the end of the file.
    pub fn take_hole(&mut self, units: u32) -> Option<u32> {
        let &(len, start) = self.by_len.range((units, 0)..).next()?;
        self.remove(start, len);
        if len > units {
            self.insert(start + units, len - units);
        }
        Some(start)
    }

    /// Best fit: the smallest hole that fits, else the end of the file.
    pub fn alloc(&mut self, units: u32) -> u32 {
        self.take_hole(units).unwrap_or_else(|| {
            let start = self.end;
            self.end += units;
            start
        })
    }

    pub fn free(&mut self, mut start: u32, mut len: u32) {
        if len == 0 {
            return;
        }
        // Merge with the run before and the run after.
        if let Some((&prev, &plen)) = self.by_start.range(..start).next_back()
            && prev + plen == start
        {
            self.remove(prev, plen);
            start = prev;
            len += plen;
        }
        if let Some(&next_len) = self.by_start.get(&(start + len)) {
            self.remove(start + len, next_len);
            len += next_len;
        }
        if start + len >= self.end {
            self.end = start;
        } else {
            self.insert(start, len);
        }
    }

    /// Units inside the used part of the file that are free.
    pub fn hole_units(&self) -> u64 {
        self.by_start.values().map(|&l| l as u64).sum()
    }
    pub fn holes(&self) -> usize {
        self.by_start.len()
    }
    /// The lowest free run of at least `units` that starts below `limit`.
    pub fn lowest_hole_below(&self, units: u32, limit: u32) -> Option<u32> {
        self.by_start
            .range(..limit)
            .find(|&(_, &len)| len >= units)
            .map(|(&start, _)| start)
    }
    /// Take a specific part of a free run found by `lowest_hole_below`.
    pub fn take_at(&mut self, start: u32, units: u32) {
        let len = self.by_start[&start];
        self.remove(start, len);
        if len > units {
            self.insert(start + units, len - units);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frees_merge_and_shrink_the_end() {
        let mut a = Alloc::from_used(4, vec![(4, 2), (8, 2), (12, 4)]);
        assert_eq!(a.end, 16);
        assert_eq!(a.hole_units(), 4);
        assert_eq!(a.alloc(2), 6);
        a.free(8, 2);
        a.free(12, 4);
        assert_eq!(a.end, 10.min(a.end));
        assert_eq!(a.end, 8);
        assert_eq!(a.alloc(3), 8);
        assert_eq!(a.end, 11);
        a.free(4, 2);
        assert_eq!(a.hole_units(), 2);
        a.free(6, 2);
        a.free(8, 3);
        assert_eq!(a.end, 4);
        assert_eq!(a.holes(), 0);
    }
}
