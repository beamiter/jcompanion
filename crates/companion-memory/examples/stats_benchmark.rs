//! Offline comparison of metadata pages with a summary or a deadline query.
use companion_memory::{
    index::{IndexStats, KindStats},
    Change, Error, Kind, Provenance, Result, Scope, Store, MAX_ENTRIES,
};
use std::time::Instant;

const NOW: u64 = 1_700_000_000_000;
const WEEK: u64 = 604_800_000;
const RUNS: usize = 21;
const KINDS: [Kind; 5] = [
    Kind::Note,
    Kind::Preference,
    Kind::ProjectKnowledge,
    Kind::Experience,
    Kind::Procedure,
];

fn fixture(scope: &Scope, body: &str) -> Result<Store> {
    let mut store = Store::in_memory()?;
    let deadlines = [None, Some(NOW), Some(NOW + WEEK), Some(NOW + WEEK + 1)];
    for i in 0..MAX_ENTRIES as usize {
        let change = Change::Put {
            scope: scope.clone(),
            key: format!("key-{i:04}"),
            value: body.to_owned(),
            source_event_id: "fixture".into(),
            expected_revision: None,
            expires_at: deadlines[i % deadlines.len()],
        };
        let provenance = Provenance {
            kind: KINDS[i % KINDS.len()],
            ..Provenance::default()
        };
        let review = store.propose_with(change, provenance)?;
        let approved = store.approve(review.id, &review.digest)?;
        store.commit(approved, NOW - 1)?;
    }
    store.set_paused(true)?;
    Ok(store)
}

fn count_pages(store: &Store, scope: &Scope) -> Result<IndexStats> {
    let mut by_kind = KINDS.map(|kind| KindStats {
        kind,
        ..KindStats::default()
    });
    let mut next_expiry_at: Option<u64> = None;
    let mut cursor = None;
    loop {
        let page = store.index_page(scope, NOW, cursor, 20, None, None)?;
        for entry in page.entries {
            let row = by_kind
                .iter_mut()
                .find(|row| row.kind == entry.kind)
                .unwrap();
            match entry.expires_at {
                Some(at) if at <= NOW => row.expired += 1,
                Some(at) => {
                    row.active += 1;
                    row.expiring_soon += u64::from(at <= NOW + WEEK);
                    next_expiry_at = Some(next_expiry_at.map_or(at, |prev| prev.min(at)));
                }
                None => row.active += 1,
            }
        }
        cursor = page.next_before_id;
        if cursor.is_none() {
            return Ok(IndexStats {
                by_kind: by_kind.into(),
                next_expiry_at,
                paused: page.paused,
            });
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Deadlines {
    entries: Vec<(u64, i64)>,
    next_after: Option<(u64, i64)>,
    paused: bool,
}

fn deadlines_from_pages(store: &Store, scope: &Scope, walk: bool) -> Result<Deadlines> {
    let mut cursor = None;
    let mut entries = Vec::new();
    loop {
        let page = store.index_page(scope, NOW, cursor, 20, None, Some(false))?;
        for row in page.entries {
            if let Some(at) = row.expires_at.filter(|&at| at <= NOW + WEEK) {
                entries.push((at, row.id));
            }
        }
        cursor = page.next_before_id;
        if cursor.is_none() {
            entries.sort_unstable();
            let more = !walk && entries.len() > 20;
            if more {
                entries.truncate(20);
            }
            return Ok(Deadlines {
                next_after: entries.last().copied().filter(|_| more),
                entries,
                paused: page.paused,
            });
        }
    }
}

fn deadlines_direct(store: &Store, scope: &Scope, walk: bool) -> Result<Deadlines> {
    let mut cursor = None;
    let mut entries = Vec::new();
    loop {
        let page = store.expiring_page(scope, NOW, NOW + WEEK, cursor, 20, None)?;
        entries.extend(
            page.entries
                .into_iter()
                .map(|row| (row.expires_at.unwrap(), row.id)),
        );
        if !walk || page.next_after.is_none() {
            return Ok(Deadlines {
                entries,
                next_after: page.next_after,
                paused: page.paused,
            });
        }
        cursor = page.next_after;
    }
}

fn measure<T: Eq + std::fmt::Debug>(
    pages: impl Fn() -> Result<T>,
    direct: impl Fn() -> Result<T>,
) -> Result<(T, [f64; 2])> {
    // Warm both paths and compare each timed result outside the timer.
    let expected = pages()?;
    assert_eq!(direct()?, expected);
    let mut samples = [Vec::with_capacity(RUNS), Vec::with_capacity(RUNS)];
    for round in 0..RUNS {
        for method in [round % 2, 1 - round % 2] {
            let start = Instant::now();
            let result = if method == 0 { pages()? } else { direct()? };
            samples[method].push(start.elapsed());
            assert_eq!(result, expected);
        }
    }
    let medians = samples.map(|mut times| {
        times.sort_unstable();
        times[RUNS / 2].as_secs_f64() * 1000.0
    });
    Ok((expected, medians))
}

fn main() -> Result<()> {
    let expiring = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => None,
        [flag] if flag == "--expiring" => Some(false),
        [flag] if flag == "--expiring-walk" => Some(true),
        _ => {
            return Err(Error::Invalid(
                "usage: stats_benchmark [--expiring|--expiring-walk]",
            ))
        }
    };
    let scope = Scope::Project("alpha".into());
    for repeats in [16, 1365] {
        let body = "私密".repeat(repeats);
        let store = fixture(&scope, &body)?;
        let (label, [pages, direct]) = if let Some(walk) = expiring {
            let (expected, times) = measure(
                || deadlines_from_pages(&store, &scope, walk),
                || deadlines_direct(&store, &scope, walk),
            )?;
            assert!(expected.paused);
            // All 1,024 matches share a single timestamp, so the full walk
            // exercises repeated seeks within that group, including a short last page.
            let count = if walk { 1024 } else { 20 };
            let positions: Vec<_> = (0..count).map(|i| (NOW + WEEK, i * 4 + 3)).collect();
            assert_eq!(expected.entries, positions);
            assert_eq!(
                expected.next_after,
                positions.last().copied().filter(|_| !walk)
            );
            (
                if walk {
                    "expiring_walk"
                } else {
                    "expiring_page"
                },
                times,
            )
        } else {
            let (expected, times) = measure(
                || count_pages(&store, &scope),
                || store.index_stats(&scope, NOW),
            )?;
            assert!(expected.paused);
            assert_eq!(expected.next_expiry_at, Some(NOW + WEEK));
            let rows = &expected.by_kind;
            assert_eq!(rows.iter().map(|s| s.active).sum::<u64>(), 3072);
            assert_eq!(rows.iter().map(|s| s.expired).sum::<u64>(), 1024);
            assert_eq!(rows.iter().map(|s| s.expiring_soon).sum::<u64>(), 1024);
            ("index_stats", times)
        };
        println!(
            "{MAX_ENTRIES} entries, {} bytes each, {RUNS} pairs | median wall time | pages {pages:.3} ms | {label} {direct:.3} ms",
            body.len()
        );
    }
    Ok(())
}
