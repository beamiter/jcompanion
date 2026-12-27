//! Offline comparison of counting metadata pages and reading one scope summary.
use companion_memory::{
    index::{IndexStats, KindStats},
    Change, Kind, Provenance, Result, Scope, Store, MAX_ENTRIES,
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

fn main() -> Result<()> {
    let scope = Scope::Project("alpha".into());
    for repeats in [16, 1365] {
        let body = "私密".repeat(repeats);
        let store = fixture(&scope, &body)?;
        // Warm both paths and independently verify the fixture distribution.
        let expected = count_pages(&store, &scope)?;
        assert_eq!(store.index_stats(&scope, NOW)?, expected);
        assert!(expected.paused);
        assert_eq!(expected.next_expiry_at, Some(NOW + WEEK));
        let rows = &expected.by_kind;
        assert_eq!(rows.iter().map(|s| s.active).sum::<u64>(), 3072);
        assert_eq!(rows.iter().map(|s| s.expired).sum::<u64>(), 1024);
        assert_eq!(rows.iter().map(|s| s.expiring_soon).sum::<u64>(), 1024);

        let mut samples = [Vec::with_capacity(RUNS), Vec::with_capacity(RUNS)];
        for round in 0..RUNS {
            for method in [round % 2, 1 - round % 2] {
                let start = Instant::now();
                let result = if method == 0 {
                    count_pages(&store, &scope)?
                } else {
                    store.index_stats(&scope, NOW)?
                };
                samples[method].push(start.elapsed());
                assert_eq!(result, expected);
            }
        }
        let [pages, stats] = samples.map(|mut times| {
            times.sort_unstable();
            times[RUNS / 2].as_secs_f64() * 1000.0
        });
        println!(
            "{MAX_ENTRIES} entries, {} bytes each, {RUNS} pairs | median wall time | pages {pages:.3} ms | index_stats {stats:.3} ms",
            body.len()
        );
    }
    Ok(())
}
