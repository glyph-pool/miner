//! Golden reference-vector replay.
//!
//! These tests need the upstream vector set. They are skipped when
//! `GLYPH_POOL_TESTDATA` and the research tree are both absent (CI without the
//! vendored vectors). One row and one chain depth keep `cargo test` bounded;
//! `glyph-pool-miner selfcheck --all` replays the full set. Both use the
//! current `core/test/data` goldens, which carry `shift` and `childAnnHash`.

use glyph_pool_miner::scoring::{Engine, EngineConfig, EngineKind, SHIFT_CAP, ann_digest};
use glyph_pool_miner::vectors::{self, Dataset, testdata_dir};

#[test]
fn reference_rows_score_exactly() {
    let Some(dir) = testdata_dir() else {
        eprintln!("reference vectors absent; skipping");
        return;
    };
    let task = dir.join("bpp9000.task");

    // Standalone row: exact score and, when the CSV carries it, shift.
    {
        let Dataset::Standalone(rows) = vectors::load(&dir.join("gt_production.csv")).unwrap()
        else {
            panic!("expected standalone vectors");
        };
        let row = rows.first().expect("at least one row");
        let mut engine =
            Engine::new(row.seed, &task, EngineKind::Scalar, EngineConfig::default()).unwrap();
        let scored = engine.score(&row.pubkey, &row.nonce).unwrap();
        assert!(scored.valid, "walk must not time out");
        assert_eq!(scored.error, row.score, "score mismatch");
        if let Some(shift) = row.shift {
            assert_eq!(scored.shift, shift, "shift mismatch");
        }
    }

    // Ant depth 0: the walk and the full best ANN (childAnnHash) must match.
    {
        let Dataset::Ant(chains) = vectors::load(&dir.join("gt_ant_production.csv")).unwrap()
        else {
            panic!("expected ant vectors");
        };
        let chain = chains
            .iter()
            .find(|chain| chain.nodes.first().is_some_and(|node| node.depth == 0))
            .expect("a chain with a depth-0 node");
        let node = &chain.nodes[0];
        let mut engine = Engine::new(
            node.seed,
            &task,
            EngineKind::Scalar,
            EngineConfig::default(),
        )
        .unwrap();
        let parent = engine.root_ann(&node.pubkey);
        let scored = engine
            .score_from_parent(
                &parent,
                0,
                &node.pubkey,
                &node.nonce,
                &node.anchor,
                SHIFT_CAP,
            )
            .unwrap();
        assert!(scored.valid);
        assert_eq!(
            scored.error, node.score,
            "chain {} score mismatch",
            chain.id
        );
        if let Some(shift) = node.shift {
            assert_eq!(scored.shift, shift, "chain {} shift mismatch", chain.id);
        }
        let expected = node
            .child_hash
            .expect("authoritative ant fixtures must carry childAnnHash");
        let digest = ann_digest(&scored.ann);
        let got = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
        assert_eq!(got, expected, "chain {} ANN mismatch", chain.id);
    }
}
