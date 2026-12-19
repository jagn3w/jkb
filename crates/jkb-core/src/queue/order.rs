//! The work queue's ordering rules, pure: position keys, the accept merge, and the global
//! order. No database, so every rule is tested on its own and the invariants by proptest.
//!
//! **Position keys (fractional indexing).** Each stored entry carries a sortable key, a string of
//! base-62 digits read as a fraction (`"V"` is 31/62). The order is the entries sorted by key, so a
//! move rewrites one entry's key — a key between its new neighbours' — and never the whole list.
//! A key is never empty and never ends in the smallest digit, so a key strictly between any two
//! distinct keys always exists.

use std::collections::{BTreeMap, HashMap, HashSet};

/// The key digits, in ascending ASCII order (so a byte comparison is a digit comparison).
const DIGITS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const BASE: usize = 62;

fn digit_of(c: u8) -> Option<usize> {
    DIGITS.iter().position(|d| *d == c)
}

/// Whether `key` is a well-formed position key: non-empty base-62 digits not ending in `0`.
#[must_use]
pub fn is_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|c| digit_of(c).is_some()) && !key.ends_with('0')
}

/// A key strictly between `a` and `b` (`None` for either end: the start or the end of the order).
/// `None` when the bounds are not both well-formed keys with `a < b`.
#[must_use]
pub fn key_between(a: Option<&str>, b: Option<&str>) -> Option<String> {
    if a.is_some_and(|a| !is_key(a)) || b.is_some_and(|b| !is_key(b)) {
        return None;
    }
    let lo = a.unwrap_or("");
    if let Some(hi) = b {
        if lo >= hi {
            return None;
        }
    }
    let out = midpoint(lo.as_bytes(), b.map(str::as_bytes))?;
    String::from_utf8(out).ok()
}

/// The midpoint of `a` and `b` (`b = None`: one past the largest key), `a < b`, after D. Greenspan's
/// "Implementing Fractional Indexing": skip the common prefix, take the middle digit when the first
/// digits are two or more apart, else keep `a`'s first digit and recurse on its rest.
fn midpoint(a: &[u8], b: Option<&[u8]>) -> Option<Vec<u8>> {
    if let Some(b) = b {
        let mut n = 0;
        while n < b.len() && a.get(n).copied().unwrap_or(DIGITS[0]) == b[n] {
            n += 1;
        }
        if n == b.len() {
            // `a`, padded with zeros, starts with all of `b`: `a >= b`.
            return None;
        }
        if n > 0 {
            let mut out = b[..n].to_vec();
            out.extend(midpoint(a.get(n..).unwrap_or(&[]), Some(&b[n..]))?);
            return Some(out);
        }
    }
    let da = match a.first() {
        Some(c) => digit_of(*c)?,
        None => 0,
    };
    let db = match b {
        Some(b) => digit_of(*b.first()?)?,
        None => BASE,
    };
    if db <= da {
        return None;
    }
    if db - da > 1 {
        return Some(vec![DIGITS[(da + db).div_ceil(2)]]);
    }
    if let Some(b) = b {
        if b.len() > 1 {
            return Some(vec![b[0]]);
        }
    }
    let mut out = vec![DIGITS[da]];
    out.extend(midpoint(a.get(1..).unwrap_or(&[]), None)?);
    Some(out)
}

/// `n` keys spread evenly over the whole range, ascending: what an accept, which writes the whole
/// order, stores. All the same width before trailing zeros are dropped, so they stay short.
#[must_use]
pub fn spread(n: usize) -> Vec<String> {
    if n == 0 {
        return Vec::new();
    }
    let slots = (n as u128) + 1;
    let mut width = 1u32;
    let mut span: u128 = BASE as u128;
    while span < slots && width < 20 {
        width += 1;
        span *= BASE as u128;
    }
    (1..=n as u128)
        .map(|i| {
            let mut v = i * span / slots;
            let mut digits = vec![DIGITS[0]; width as usize];
            for d in digits.iter_mut().rev() {
                *d = DIGITS[(v % BASE as u128) as usize];
                v /= BASE as u128;
            }
            while digits.last() == Some(&DIGITS[0]) {
                digits.pop();
            }
            String::from_utf8(digits).unwrap_or_default()
        })
        .collect()
}

/// Give every entry at or before `through` a key, leaving the keys already there: each keyless one
/// gets a key between the nearest keyed entries around it. When the stored keys do not leave room
/// (two equal keys, which only a concurrent writer could leave), every entry through `through` and
/// every keyed one after it is given a fresh spread key, in order.
pub fn assign_keys(keys: &mut [Option<String>], through: usize) {
    let through = through.min(keys.len().saturating_sub(1));
    if keys.is_empty() {
        return;
    }
    for i in 0..=through {
        if keys[i].is_some() {
            continue;
        }
        let prev = keys[..i].iter().rev().find_map(Option::as_deref);
        let next = keys[i + 1..].iter().find_map(Option::as_deref);
        if let Some(k) = key_between(prev, next) {
            keys[i] = Some(k);
        } else {
            respread(keys, through);
            return;
        }
    }
}

fn respread(keys: &mut [Option<String>], through: usize) {
    let chosen: Vec<usize> = (0..keys.len())
        .filter(|&i| i <= through || keys[i].is_some())
        .collect();
    for (i, k) in chosen.into_iter().zip(spread(keys.len())) {
        keys[i] = Some(k);
    }
    // The ones after `through` with no key keep none; everything chosen is in ascending order
    // because `spread` is ascending and `chosen` is in index order.
}

/// The accept merge, by index into `current` (the order now, every entry once):
/// - a pinned entry keeps its position (clamped to the length);
/// - the proposal's entries fill the free positions in proposal order;
/// - the entries the proposal left out follow, in their order now.
///
/// Answers a permutation of `0..current.len()`: the new order. A proposal naming an entry that is
/// not in `current`, or one twice, has the extra names ignored (the caller refuses them first).
#[must_use]
pub fn merge(current: &[(String, bool)], proposal: &[String]) -> Vec<usize> {
    let n = current.len();
    let index: HashMap<&str, usize> = current
        .iter()
        .enumerate()
        .map(|(i, (uid, _))| (uid.as_str(), i))
        .collect();
    let mut out: Vec<Option<usize>> = vec![None; n];
    // Pins: positions are distinct and `< n` when `current` is the whole order, so each keeps its
    // own; the clamp, and the walk down to a free position, only guard a caller that breaks that.
    let pins: Vec<usize> = (0..n).filter(|&i| current[i].1).collect();
    for &i in pins.iter().rev() {
        let mut at = i.min(n - 1);
        while out[at].is_some() && at > 0 {
            at -= 1;
        }
        if out[at].is_none() {
            out[at] = Some(i);
        }
    }
    let placed: HashSet<usize> = out.iter().flatten().copied().collect();
    let mut seen = HashSet::new();
    let fill = proposal
        .iter()
        .filter_map(|u| index.get(u.as_str()).copied())
        .chain(0..n)
        .filter(|i| !placed.contains(i))
        .filter(|i| seen.insert(*i));
    let mut free = (0..n)
        .filter(|&i| out[i].is_none())
        .collect::<Vec<_>>()
        .into_iter();
    for i in fill {
        if let Some(at) = free.next() {
            out[at] = Some(i);
        }
    }
    out.into_iter().flatten().collect()
}

/// One stored global entry, as [`global_order`] reads it: the entry, its position key, and whether
/// the operator pinned it. Its repo is not taken from what was recorded: the repo order that lists
/// the uid now says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalEntry {
    /// The entry.
    pub uid: String,
    /// Its position key.
    pub key: String,
    /// Pinned by the operator.
    pub pinned: bool,
}

/// Where an entry sorts: an anchor key, a side (0 just before the entry anchored at that key, 1 at
/// it), then repo and index in that repo's order, which break every remaining tie.
type SortKey = (String, u8, String, usize);

/// The global order: the stored global entries, with each repo's current order imposed on them.
/// Pins belong to entries, never to positions. `repos` is each repo's view order now (stubs
/// included); the answer is `(uid, repo)`, every listed entry exactly once, and restricted to any
/// repo it is that repo's order.
/// 1. A stored uid no repo order lists is dropped; one listed twice keeps its first stored record.
/// 2. A repo's unpinned stored entries take back that repo's unpinned keys, ascending, in the repo's
///    order: the turns a global ranking gave the repo survive a repo reorder.
/// 3. A pinned entry keeps its key. Walking a repo's pins from its last to its first, one whose key
///    is not below the next pin's anchor is anchored just before that pin: two pins the repo orders
///    against their keys are the only case in which a pin moves, and only as far as forced.
/// 4. An unpinned entry the repo ranks ahead of a pin but whose key is after it goes just before the
///    pin; one ranked after a pin but keyed before it goes just after the pin. It takes no other
///    repo's turn.
/// 5. Sort by (anchor key, side, repo, index).
/// 6. An entry never stored goes right after its nearest placed predecessor in its repo's order, or,
///    with none, just before its nearest placed successor; a repo with nothing placed is appended at
///    the end, repos by name, in its order.
#[must_use]
pub fn global_order(
    stored: &[GlobalEntry],
    repos: &BTreeMap<String, Vec<String>>,
) -> Vec<(String, String)> {
    let mut where_listed: HashMap<&str, (&str, usize)> = HashMap::new();
    for (repo, order) in repos {
        for (i, uid) in order.iter().enumerate() {
            where_listed
                .entry(uid.as_str())
                .or_insert((repo.as_str(), i));
        }
    }
    let mut record: HashMap<&str, &GlobalEntry> = HashMap::new();
    for e in stored {
        if where_listed.contains_key(e.uid.as_str()) {
            record.entry(e.uid.as_str()).or_insert(e);
        }
    }
    let mut sort_keys: Vec<(SortKey, &str, &str)> = Vec::new();
    for (repo, order) in repos {
        let live: Vec<(usize, &GlobalEntry)> = order
            .iter()
            .enumerate()
            .filter(|(i, uid)| where_listed.get(uid.as_str()) == Some(&(repo.as_str(), *i)))
            .filter_map(|(i, uid)| record.get(uid.as_str()).map(|e| (i, *e)))
            .collect();
        // 2. The repo's unpinned turns, re-handed in the repo's order.
        let mut turns: Vec<&str> = live
            .iter()
            .filter(|(_, e)| !e.pinned)
            .map(|(_, e)| e.key.as_str())
            .collect();
        turns.sort_unstable();
        let mut turns = turns.into_iter();
        let mut key_of: HashMap<usize, &str> = HashMap::new();
        for (i, e) in &live {
            if e.pinned {
                key_of.insert(*i, e.key.as_str());
            } else if let Some(k) = turns.next() {
                key_of.insert(*i, k);
            }
        }
        // 3. Pins anchor, from the repo's last to its first.
        let pins: Vec<usize> = live
            .iter()
            .filter(|(_, e)| e.pinned)
            .map(|(i, _)| *i)
            .collect();
        let mut anchor: HashMap<usize, (String, u8)> = HashMap::new();
        let mut next: Option<(String, u8)> = None;
        for &i in pins.iter().rev() {
            let own = (key_of[&i].to_owned(), 1u8);
            let a = match &next {
                Some(n) if own >= *n => (n.0.clone(), 0),
                _ => own,
            };
            anchor.insert(i, a.clone());
            next = Some(a);
        }
        // 4 and 5. Every live entry's sort key; unpinned ones clamped between their nearest pins.
        for (i, e) in &live {
            let at = if e.pinned {
                anchor[i].clone()
            } else {
                let own = (key_of[i].to_owned(), 1u8);
                let after = pins.iter().find(|&&p| p > *i).map(|p| &anchor[p]);
                let before = pins.iter().rev().find(|&&p| p < *i).map(|p| &anchor[p]);
                match (before, after) {
                    (_, Some(a)) if own >= *a => a.clone(),
                    (Some(b), _) if own <= *b => b.clone(),
                    _ => own,
                }
            };
            sort_keys.push((
                (at.0, at.1, repo.clone(), *i),
                e.uid.as_str(),
                repo.as_str(),
            ));
        }
    }
    sort_keys.sort();
    let placed: Vec<(&str, &str)> = sort_keys.iter().map(|(_, u, r)| (*u, *r)).collect();
    place_unstored(&placed, repos, &where_listed)
}

/// Step 6 of [`global_order`]: entries never stored, around their placed neighbours in their repo's
/// order. `placed` is the sorted stored entries; `where_listed` names each uid's repo and index.
fn place_unstored(
    placed: &[(&str, &str)],
    repos: &BTreeMap<String, Vec<String>>,
    where_listed: &HashMap<&str, (&str, usize)>,
) -> Vec<(String, String)> {
    let placed_set: HashSet<&str> = placed.iter().map(|(u, _)| *u).collect();
    let mut before: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut after: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut unplaced_repos: Vec<&str> = Vec::new();
    for (repo, order) in repos {
        let mine: Vec<&str> = order
            .iter()
            .enumerate()
            .filter(|(i, uid)| where_listed.get(uid.as_str()) == Some(&(repo.as_str(), *i)))
            .map(|(_, u)| u.as_str())
            .collect();
        if !mine.iter().any(|u| placed_set.contains(u)) {
            unplaced_repos.push(repo.as_str());
            continue;
        }
        let mut last: Option<&str> = None;
        let mut leading: Vec<&str> = Vec::new();
        for uid in mine {
            if placed_set.contains(uid) {
                if last.is_none() && !leading.is_empty() {
                    before.insert(uid, std::mem::take(&mut leading));
                }
                last = Some(uid);
            } else if let Some(l) = last {
                after.entry(l).or_default().push(uid);
            } else {
                leading.push(uid);
            }
        }
    }
    let mut out = Vec::new();
    for &(uid, repo) in placed {
        for b in before.get(uid).into_iter().flatten() {
            out.push(((*b).to_owned(), repo.to_owned()));
        }
        out.push((uid.to_owned(), repo.to_owned()));
        for a in after.get(uid).into_iter().flatten() {
            out.push(((*a).to_owned(), repo.to_owned()));
        }
    }
    for repo in unplaced_repos {
        for (i, uid) in repos[repo].iter().enumerate() {
            if where_listed.get(uid.as_str()) == Some(&(repo, i)) {
                out.push((uid.clone(), repo.to_owned()));
            }
        }
    }
    out
}

/// The keys a write stores for a view, in view order, given the keys its entries hold now: the
/// longest run of well-formed keys already ascending in view order is kept, and every other entry
/// gets a key between its neighbours. So a write rewrites as few keys as the order allows (one, for
/// a move in a consistent queue), and the stored keys ascend in view order: deriving the view again
/// from them gives the same order.
#[must_use]
pub fn materialize(existing: &[Option<String>]) -> Vec<String> {
    // Longest strictly ascending subsequence of the valid keys (patience sorting).
    let candidates: Vec<(usize, &str)> = existing
        .iter()
        .enumerate()
        .filter_map(|(i, k)| k.as_deref().filter(|k| is_key(k)).map(|k| (i, k)))
        .collect();
    let mut tails: Vec<usize> = Vec::new(); // index into `candidates` ending each run length
    let mut prev: Vec<Option<usize>> = vec![None; candidates.len()];
    for (c, (_, key)) in candidates.iter().enumerate() {
        let at = tails.partition_point(|&t| candidates[t].1 < *key);
        if at > 0 {
            prev[c] = Some(tails[at - 1]);
        }
        if at == tails.len() {
            tails.push(c);
        } else {
            tails[at] = c;
        }
    }
    let mut keys: Vec<Option<String>> = vec![None; existing.len()];
    let mut at = tails.last().copied();
    while let Some(c) = at {
        let (i, key) = candidates[c];
        keys[i] = Some(key.to_owned());
        at = prev[c];
    }
    if !keys.is_empty() {
        let last = keys.len() - 1;
        assign_keys(&mut keys, last);
    }
    keys.into_iter().map(Option::unwrap_or_default).collect()
}

/// The first repo whose relative order `order` breaks, as `(repo, uid placed too early)`: what a
/// global move or proposal is refused with. `order` may name a subset of each repo's entries; the
/// ones it names must keep their repo's relative order.
#[must_use]
pub fn breaks_repo_order<'a>(
    order: &'a [(String, String)],
    repos: &BTreeMap<String, Vec<String>>,
) -> Option<(&'a str, &'a str)> {
    let mut last: HashMap<&str, usize> = HashMap::new();
    for (uid, repo) in order {
        let Some(at) = repos
            .get(repo)
            .and_then(|o| o.iter().position(|u| u == uid))
        else {
            continue;
        };
        if let Some(prev) = last.get(repo.as_str()) {
            if at < *prev {
                return Some((repo.as_str(), uid.as_str()));
            }
        }
        last.insert(repo.as_str(), at);
    }
    None
}
