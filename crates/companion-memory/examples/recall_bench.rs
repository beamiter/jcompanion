//! Reproducible, offline full-scope recall timing. No profile or external input.
use companion_memory::{
    Change, Provenance, Result, Scope, Store, MAX_ENTRIES, MAX_SOURCE_REFS, MAX_VALUE_BYTES,
};
use std::time::Instant;

fn evidence(index: i64) -> Vec<String> {
    (0..MAX_SOURCE_REFS)
        .map(|n| format!("evt:review:{index:04}:{n}"))
        .collect()
}

fn main() -> Result<()> {
    let cited = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "--cited" => true,
        _ => panic!("usage: recall_bench [--cited]"),
    };
    let mut store = Store::in_memory()?;
    let scope = Scope::Project("demo".into());
    let body = "缓存文件和应用配置共享同一个目录。 Local workspace preferences stay on disk. ";
    let target = "Rust 编译项目 release packaging verification for deployment";
    let filler = if cited {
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
            scope: scope.clone(),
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
    println!(
        "{MAX_ENTRIES} entries, {} bytes of filler, {} source refs each",
        filler.len(),
        if cited { MAX_SOURCE_REFS } else { 0 }
    );
    for (label, question, expected) in [
        (
            "English",
            "release packaging verification for deployment",
            1,
        ),
        ("Chinese", "如何检查编译速度及依赖关系", 1),
        (
            "Mixed",
            "Rust 编译项目 release packaging verification for deployment",
            1,
        ),
        ("No match", "quantum tunneling stellar physics", 4),
        ("All match", "workspace preferences", 4),
    ] {
        let mut samples = [0.; 9];
        for elapsed in &mut samples {
            let start = Instant::now();
            let rows = store.retrieve_relevant_assessed(&scope, question, 5000, 4)?;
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
