//! The work queue's ordering rules, pure: position keys, the accept merge, and the global
//! interleaving. No database, so every rule is tested on its own and the invariants by proptest.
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

/// One entry of the interleaved global order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    /// The entry.
    pub uid: String,
    /// Its repo.
    pub repo: String,
    /// The stored global slot it fills (an index into the `slots` given), or `None` for an entry
    /// the interleaving has not placed yet.
    pub slot: Option<usize>,
}

/// The global order: an interleaving of the repos' orders, never an order of its own.
///
/// `slots` is the stored global order, `(uid, repo)` in key order; it says only **which repo comes
/// next**. A slot whose entry is no longer in its repo's order is dropped, and a repo's remaining
/// slots are filled with that repo's entries **in that repo's order** — so the answer, restricted to
/// any one repo, is that repo's order, whatever was stored. A repo's entries past its slots follow
/// its last slot, in its order (a repo with no slot at all goes at the end, repos by name).
#[must_use]
pub fn interleave(
    slots: &[(String, String)],
    repos: &BTreeMap<String, Vec<String>>,
) -> Vec<Placed> {
    let mut used: HashSet<&str> = HashSet::new();
    let valid: Vec<usize> = (0..slots.len())
        .filter(|&i| {
            let (uid, repo) = &slots[i];
            repos.get(repo).is_some_and(|o| o.contains(uid)) && used.insert(uid.as_str())
        })
        .collect();
    let mut taken: HashMap<&str, usize> = HashMap::new();
    let mut last_slot: HashMap<&str, usize> = HashMap::new();
    for (at, &i) in valid.iter().enumerate() {
        last_slot.insert(slots[i].1.as_str(), at);
    }
    let rest = |repo: &str, from: usize| -> Vec<Placed> {
        repos
            .get(repo)
            .map(|o| {
                o.iter()
                    .skip(from)
                    .map(|uid| Placed {
                        uid: uid.clone(),
                        repo: repo.to_owned(),
                        slot: None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for (at, &i) in valid.iter().enumerate() {
        let repo = slots[i].1.as_str();
        let k = taken.entry(repo).or_insert(0);
        let uid = repos[repo][*k].clone();
        *k += 1;
        out.push(Placed {
            uid,
            repo: repo.to_owned(),
            slot: Some(i),
        });
        if last_slot.get(repo) == Some(&at) {
            out.extend(rest(repo, *k));
        }
    }
    for repo in repos.keys() {
        if !last_slot.contains_key(repo.as_str()) {
            out.extend(rest(repo, 0));
        }
    }
    out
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
