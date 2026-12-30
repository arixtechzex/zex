//! Persistent maps keyed by name. The analysis keeps facts about a function's names
//! for every program point and every path, and neighbouring points differ in only a
//! few names, so the maps share structure.
//!
//! It's a treap: a search tree by name, and a heap by a priority derived from the
//! name. The shape therefore depends only on the keys, and maps derived from one
//! another have entire subtrees in common.

use std::rc::Rc;

use zex_syntax::ast::NodeId;
use zex_syntax::limits::{self, work};

#[derive(Debug)]
pub(crate) struct Map<V>(Option<Rc<Node<V>>>);

#[derive(Clone, Debug)]
struct Node<V> {
    key: NodeId,
    len: u32,
    val: V,
    /// Names below `key`, and those above it
    lo: Map<V>,
    hi: Map<V>,
}

impl<V> Default for Map<V> {
    fn default() -> Map<V> {
        Map(None)
    }
}

impl<V> Clone for Map<V> {
    fn clone(&self) -> Map<V> {
        Map(self.0.clone())
    }
}

/// Heap priority of a name. No two names share one.
fn rank(k: NodeId) -> u32 {
    let x = (k.0 ^ (k.0 >> 16)).wrapping_mul(0x45d9_f3b5);
    let x = (x ^ (x >> 15)).wrapping_mul(0x2c1b_3c6d);
    x ^ (x >> 16)
}

impl<V> Map<V> {
    pub fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |n| n.len as usize)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub fn get(&self, k: &NodeId) -> Option<&V> {
        let mut at = self;
        while let Some(n) = &at.0 {
            at = match k.cmp(&n.key) {
                std::cmp::Ordering::Equal => return Some(&n.val),
                std::cmp::Ordering::Less => &n.lo,
                std::cmp::Ordering::Greater => &n.hi,
            };
        }
        None
    }

    pub fn contains_key(&self, k: &NodeId) -> bool {
        self.get(k).is_some()
    }

    /// All names in order, with their values.
    pub fn iter(&self) -> Iter<'_, V> {
        let mut it = Iter(Vec::new());
        it.down(self);
        it
    }

    pub fn keys(&self) -> impl Iterator<Item = &NodeId> {
        self.iter().map(|(k, _)| k)
    }

    fn same_part(&self, o: &Map<V>) -> bool {
        match (&self.0, &o.0) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    /// Whether both maps have the same names, with `f` true for each pair of values.
    /// `f` has to be reflexive, because shared subtrees are skipped.
    pub fn all_same(&self, o: &Map<V>, f: &impl Fn(&V, &V) -> bool) -> bool {
        work(1, &limits::OWN);
        match (&self.0, &o.0) {
            (Some(a), Some(b)) => {
                Rc::ptr_eq(a, b)
                    || a.key == b.key
                        && a.len == b.len
                        && f(&a.val, &b.val)
                        && a.lo.all_same(&b.lo, f)
                        && a.hi.all_same(&b.hi, f)
            }
            (None, None) => true,
            _ => false,
        }
    }
}

impl<V: Clone> Map<V> {
    fn node(key: NodeId, val: V, lo: Map<V>, hi: Map<V>) -> Map<V> {
        work(1, &limits::OWN);
        let len = (1 + lo.len() + hi.len()) as u32;
        Map(Some(Rc::new(Node {
            key,
            len,
            val,
            lo,
            hi,
        })))
    }

    pub fn insert(&mut self, k: NodeId, v: V) {
        work(1, &limits::OWN);
        match &mut self.0 {
            // A node with a higher priority than `k` can't be below it.
            Some(n) if n.key == k || rank(n.key) > rank(k) => {
                let n = Rc::make_mut(n);
                match k.cmp(&n.key) {
                    std::cmp::Ordering::Equal => n.val = v,
                    std::cmp::Ordering::Less => n.lo.insert(k, v),
                    std::cmp::Ordering::Greater => n.hi.insert(k, v),
                }
                n.len = (1 + n.lo.len() + n.hi.len()) as u32;
            }
            _ => {
                let (lo, _, hi) = std::mem::take(self).split(k);
                *self = Map::node(k, v, lo, hi);
            }
        }
    }

    pub fn remove(&mut self, k: &NodeId) {
        if self.contains_key(k) {
            let (lo, _, hi) = std::mem::take(self).split(*k);
            *self = lo.then(hi);
        }
    }

    /// Splits into the names before `k`, the value of `k`, and the names after it.
    fn split(self, k: NodeId) -> (Map<V>, Option<V>, Map<V>) {
        let Some(n) = self.0 else {
            return (Map(None), None, Map(None));
        };
        let n = Rc::unwrap_or_clone(n);
        match k.cmp(&n.key) {
            std::cmp::Ordering::Equal => (n.lo, Some(n.val), n.hi),
            std::cmp::Ordering::Less => {
                let (a, v, b) = n.lo.split(k);
                (a, v, Map::node(n.key, n.val, b, n.hi))
            }
            std::cmp::Ordering::Greater => {
                let (a, v, b) = n.hi.split(k);
                (Map::node(n.key, n.val, n.lo, a), v, b)
            }
        }
    }

    /// Concatenates two maps. All names in `o` must come after ours.
    fn then(self, o: Map<V>) -> Map<V> {
        match (self.0, o.0) {
            (Some(a), Some(b)) if rank(a.key) > rank(b.key) => {
                let a = Rc::unwrap_or_clone(a);
                Map::node(a.key, a.val, a.lo, a.hi.then(Map(Some(b))))
            }
            (Some(a), Some(b)) => {
                let b = Rc::unwrap_or_clone(b);
                Map::node(b.key, b.val, Map(Some(a)).then(b.lo), b.hi)
            }
            (a, b) => Map(a.or(b)),
        }
    }

    /// Union of both maps. `f` merges the values of names in both, with `None` meaning
    /// "keep ours". It must return that for equal values.
    pub fn join(&self, o: &Map<V>, f: &impl Fn(&V, &V) -> Option<V>) -> Map<V> {
        work(1, &limits::OWN);
        let (a, b) = match (&self.0, &o.0) {
            (Some(a), Some(b)) if !Rc::ptr_eq(a, b) => (a, b),
            (None, _) => return o.clone(),
            _ => return self.clone(),
        };
        if a.key != b.key && rank(a.key) < rank(b.key) {
            let (lo, _, hi) = self.clone().split(b.key);
            return Map::node(b.key, b.val.clone(), lo.join(&b.lo, f), hi.join(&b.hi, f));
        }
        let (lo, val, hi) = match a.key == b.key {
            true => (b.lo.clone(), f(&a.val, &b.val), b.hi.clone()),
            false => {
                let (lo, _, hi) = o.clone().split(a.key);
                (lo, None, hi)
            }
        };
        let (lo, hi) = (a.lo.join(&lo, f), a.hi.join(&hi, f));
        if val.is_none() && lo.same_part(&a.lo) && hi.same_part(&a.hi) {
            return self.clone();
        }
        let val = val.unwrap_or_else(|| a.val.clone());
        Map::node(a.key, val, lo, hi)
    }
}

pub(crate) struct Iter<'m, V>(Vec<&'m Node<V>>);

impl<'m, V> Iter<'m, V> {
    fn down(&mut self, mut m: &'m Map<V>) {
        while let Some(n) = &m.0 {
            self.0.push(n);
            m = &n.lo;
        }
    }
}

impl<'m, V> Iterator for Iter<'m, V> {
    type Item = (&'m NodeId, &'m V);

    fn next(&mut self) -> Option<Self::Item> {
        let n = self.0.pop()?;
        self.down(&n.hi);
        Some((&n.key, &n.val))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Running the same steps on a `BTreeMap` gives the same map.
    #[test]
    fn like_a_btree_map() {
        let mut x = 1u64;
        let mut random = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut maps = vec![(Map::default(), BTreeMap::new())];
        for step in 0..20_000 {
            let at = random(maps.len() as u64) as usize;
            let (mut m, mut b) = maps[at].clone();
            match random(4) {
                0 | 1 => {
                    for _ in 0..1 + random(5) {
                        let k = NodeId(random(60) as u32);
                        m.insert(k, step % 7);
                        b.insert(k, step % 7);
                    }
                }
                2 => {
                    let k = NodeId(random(60) as u32);
                    m.remove(&k);
                    b.remove(&k);
                }
                _ => {
                    let (n, c) = &maps[random(maps.len() as u64) as usize];
                    let max = |x: &u64, y: &u64| (y > x).then_some(*y);
                    m = m.join(n, &max);
                    for (k, v) in c {
                        let e = b.entry(*k).or_insert(*v);
                        *e = (*e).max(*v);
                    }
                }
            }
            assert!(m.iter().eq(b.iter()), "step {step}");
            assert_eq!(m.len(), b.len());
            for (n, c) in &maps {
                assert_eq!(m.all_same(n, &|x, y| x == y), b == *c);
                assert!(n.iter().eq(c.iter()));
            }
            match maps.len() < 20 {
                true => maps.push((m, b)),
                false => maps[at] = (m, b),
            }
        }
    }
}
