use crate::error::Result;
use crate::objects::{Commit, ObjectStore, Oid};
use std::collections::{HashMap, HashSet, VecDeque};

const COLOR_A: u8 = 0b01;
const COLOR_B: u8 = 0b10;
const COLOR_BOTH: u8 = COLOR_A | COLOR_B;

/// Return `true` if `ancestor` is reachable from `descendant` (inclusive).
pub fn is_ancestor(store: &ObjectStore, ancestor: Oid, descendant: Oid) -> Result<bool> {
    if ancestor == descendant {
        return Ok(true);
    }
    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    queue.push_back(descendant);
    visited.insert(descendant);

    while let Some(cur) = queue.pop_front() {
        let raw = store.read_object(cur)?;
        let commit = Commit::parse(&raw.body)?;
        for parent in commit.parents {
            if parent == ancestor {
                return Ok(true);
            }
            if visited.insert(parent) {
                queue.push_back(parent);
            }
        }
    }
    Ok(false)
}

/// Find all maximal common ancestors (merge bases) of commits `a` and `b` using
/// ancestor coloring over the commit DAG.
pub fn find_merge_bases(store: &ObjectStore, a: Oid, b: Oid) -> Result<Vec<Oid>> {
    if a == b {
        return Ok(vec![a]);
    }

    let mut colors: HashMap<Oid, u8> = HashMap::new();
    let mut parents_cache: HashMap<Oid, Vec<Oid>> = HashMap::new();
    let mut timestamps: HashMap<Oid, i64> = HashMap::new();

    // Bidirectional BFS coloring all ancestors reachable from `a` and `b`.
    let mut queue: VecDeque<(Oid, u8)> = VecDeque::new();
    colors.insert(a, COLOR_A);
    colors.insert(b, COLOR_B);
    queue.push_back((a, COLOR_A));
    queue.push_back((b, COLOR_B));

    let mut common = HashSet::new();
    while let Some((cur, color)) = queue.pop_front() {
        let cur_color = colors.get(&cur).copied().unwrap_or(0);
        if cur_color == COLOR_BOTH {
            common.insert(cur);
        }

        let parents = if let Some(cached) = parents_cache.get(&cur) {
            cached.clone()
        } else {
            let raw = store.read_object(cur)?;
            let commit = Commit::parse(&raw.body)?;
            timestamps.insert(cur, commit.committer.timestamp);
            parents_cache.insert(cur, commit.parents.clone());
            commit.parents
        };

        for p in parents {
            let entry = colors.entry(p).or_insert(0);
            let prev = *entry;
            *entry |= color;
            if *entry == COLOR_BOTH {
                common.insert(p);
            }
            if *entry != prev {
                queue.push_back((p, color));
            }
        }
    }

    if common.is_empty() {
        return Ok(Vec::new());
    }

    // Mark every commit strictly reachable as an ancestor of another common ancestor as non-maximal.
    let mut non_maximal = HashSet::new();
    for &cand in &common {
        if let Some(parents) = parents_cache.get(&cand) {
            let mut stack: Vec<Oid> = parents.clone();
            let mut seen = HashSet::new();
            while let Some(anc) = stack.pop() {
                if !seen.insert(anc) {
                    continue;
                }
                if common.contains(&anc) {
                    non_maximal.insert(anc);
                }
                if let Some(anc_parents) = parents_cache.get(&anc) {
                    stack.extend(anc_parents.iter().copied());
                }
            }
        }
    }

    let mut bases: Vec<Oid> = common
        .into_iter()
        .filter(|oid| !non_maximal.contains(oid))
        .collect();
    bases.sort_by(|x, y| {
        let tx = timestamps.get(x).copied().unwrap_or(0);
        let ty = timestamps.get(y).copied().unwrap_or(0);
        ty.cmp(&tx).then_with(|| x.cmp(y))
    });
    Ok(bases)
}

/// Find the best merge base (single LCA) of commits `a` and `b`, or `None` if disjoint.
pub fn find_merge_base(store: &ObjectStore, a: Oid, b: Oid) -> Result<Option<Oid>> {
    Ok(find_merge_bases(store, a, b)?.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objects::ObjectKind;
    use crate::repo::Signature;
    use tempfile::TempDir;

    fn mk_commit(store: &ObjectStore, parents: Vec<Oid>, ts: i64, msg: &str) -> Oid {
        let tree = store.write_object(ObjectKind::Tree, b"").expect("tree");
        let sig = Signature {
            name: "A".into(),
            email: "a@example.com".into(),
            timestamp: ts,
            tz_offset: "+0000".into(),
        };
        let c = Commit::new(tree, parents, sig.clone(), sig, format!("{msg}\n"));
        store.write_raw(&c.to_raw()).expect("commit")
    }

    #[test]
    fn linear_fork_diamond_crisscross_and_disjoint() {
        let dir = TempDir::new().expect("tempdir");
        let store = ObjectStore::new(dir.path().join("objects"));

        let root = mk_commit(&store, vec![], 1, "root");
        let other_root = mk_commit(&store, vec![], 2, "other");
        assert_eq!(
            find_merge_base(&store, root, other_root).expect("disjoint"),
            None
        );
        assert_eq!(
            find_merge_base(&store, root, root).expect("same"),
            Some(root)
        );

        let a1 = mk_commit(&store, vec![root], 3, "a1");
        let b1 = mk_commit(&store, vec![root], 4, "b1");
        assert_eq!(
            find_merge_base(&store, root, a1).expect("linear"),
            Some(root)
        );
        assert_eq!(find_merge_base(&store, a1, b1).expect("fork"), Some(root));
        assert!(is_ancestor(&store, root, a1).expect("anc"));
        assert!(!is_ancestor(&store, a1, b1).expect("not anc"));

        // Diamond merge
        let m = mk_commit(&store, vec![a1, b1], 5, "merge");
        let tip = mk_commit(&store, vec![m], 6, "tip");
        assert_eq!(find_merge_base(&store, tip, a1).expect("diamond"), Some(a1));

        // Crisscross: x merges (a1, b1) and y merges (b1, a1)
        let x = mk_commit(&store, vec![a1, b1], 10, "x");
        let y = mk_commit(&store, vec![b1, a1], 11, "y");
        let mut bases = find_merge_bases(&store, x, y).expect("crisscross");
        bases.sort();
        let mut expected = vec![a1, b1];
        expected.sort();
        assert_eq!(bases, expected);
        // Deterministic pick: higher timestamp (b1 = 4 > a1 = 3).
        assert_eq!(find_merge_base(&store, x, y).expect("best"), Some(b1));
    }
}
