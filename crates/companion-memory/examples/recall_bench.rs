//! Reproducible, offline full-scope recall timing. No profile or external input.
use companion_memory::{
    Change, Provenance, Result, Scope, Store, MAX_ENTRIES, MAX_SOURCE_REFS, MAX_VALUE_BYTES,
};
use std::time::{Duration, Instant};

fn evidence(index: i64) -> Vec<String> {
    (0..MAX_SOURCE_REFS)
        .map(|n| format!("evt:review:{index:04}:{n}"))
        .collect()
}

fn scope_walk(store: &Store) -> Result<()> {
    // Follow the same 16-scope pages as the daemon. Exclude correctness
    // assertions from the timed interval, especially on short pages.
    let mut samples = [Duration::ZERO; 9];
    for elapsed in &mut samples {
        let mut after = None;
        let mut count = 0;
        loop {
            let start = Instant::now();
            let (page, next) = store.list_scopes(after.as_deref(), 16)?;
            *elapsed += start.elapsed();
            assert_eq!(page.len(), 16);
            for scope in page {
                assert_eq!(scope, Scope::Project(format!("demo-{count:04}")));
                count += 1;
            }
            if count == MAX_ENTRIES {
                assert!(next.is_none());
                break;
            }
            assert_eq!(next, Some(format!("project:demo-{:04}", count - 1)));
            after = next;
        }
    }
    samples.sort();
    println!("{MAX_ENTRIES} scopes, 16 per page, median {:?}", samples[4]);
    Ok(())
}

fn main() -> Result<()> {
    let (cited, scopes) = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => (false, false),
        [arg] if arg == "--cited" => (true, false),
        [arg] if arg == "--scopes" => (false, true),
        _ => panic!("usage: recall_bench [--cited | --scopes]"),
    };
    let mut store = Store::in_memory()?;
    let scope = Scope::Project("demo".into());
    let body = "缓存文件和应用配置共享同一个目录。 Local workspace preferences stay on disk. ";
    let target = "Rust 编译项目 release packaging verification for deployment";
    let filler = if cited || scopes {
        body.to_owned()
    } else {
        body.repeat((MAX_VALUE_BYTES - target.len()) / body.len())
    };
    for index in 0..MAX_ENTRIES {
        let mut value = if index == 0 {
            format!("{filler}{target}")
        } else {
            filler.clone()
        };
        let mut provenance = Provenance::default();
        if cited {
            value.push_str(&format!(" {index:04}"));
            provenance.source_refs = evidence(index);
        }
        let change = Change::Put {
            scope: if scopes {
                Scope::Project(format!("demo-{index:04}"))
            } else {
                scope.clone()
            },
            key: format!("item-{index:04}"),
            value,
            source_event_id: "synthetic".into(),
            expected_revision: None,
            expires_at: None,
        };
        let review = store.propose_with(change, provenance)?;
        let approved = store.approve(review.id, &review.digest)?;
        store.commit(approved, index as u64 + 1)?;
    }
    if scopes {
        return scope_walk(&store);
    }
    println!(
        "{MAX_ENTRIES} entries, {} bytes of filler, {} source refs each",
        filler.len(),
        if cited { MAX_SOURCE_REFS } else { 0 }
    );
    for (label, question, expected, literal) in [
        (
            "English",
            "release packaging verification for deployment",
            1,
            false,
        ),
        ("Chinese", "如何检查编译速度及依赖关系", 1, false),
        (
            "Mixed",
            "Rust 编译项目 release packaging verification for deployment",
            1,
            false,
        ),
        ("No match", "quantum tunneling stellar physics", 4, false),
        ("All match", "workspace preferences", 4, false),
        ("Recent", "", 4, true),
        ("Literal", "PREFERENCES", 4, true),
    ] {
        let mut samples = [0.; 9];
        for elapsed in &mut samples {
            let start = Instant::now();
            let rows = if literal {
                store.retrieve_assessed(&scope, question, 5000, 4)?
            } else {
                store.retrieve_relevant_assessed(&scope, question, 5000, 4)?
            };
            *elapsed = start.elapsed().as_secs_f64() * 1000.;
            assert_eq!(rows.len(), expected);
            for (i, (entry, metadata)) in rows.iter().enumerate() {
                let id = if expected == 1 {
                    1
                } else {
                    MAX_ENTRIES - i as i64
                };
                assert_eq!(entry.id, id);
                if cited {
                    assert_eq!(metadata.provenance.source_refs, evidence(id - 1));
                    assert!(entry.value.ends_with(&format!(" {:04}", id - 1)));
                }
            }
        }
        samples.sort_by(f64::total_cmp);
        println!("{label:12} median {:7.2} ms", samples[samples.len() / 2]);
    }
    Ok(())
}
