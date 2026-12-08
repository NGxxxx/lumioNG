use super::*;
use mongodb::bson::{doc, oid::ObjectId};

fn st(docs: Vec<Document>) -> impl Stream<Item = Result<Document, AppError>> + Unpin {
    futures::stream::iter(docs.into_iter().map(Ok))
}

fn opts(key: &str, ignore: &[&str]) -> DiffOptions {
    DiffOptions { key: key.into(), ignore_fields: ignore.iter().map(|s| s.to_string()).collect(), cap: MAX_DIFF_KEYS }
}

async fn run(src: Vec<Document>, dst: Vec<Document>, o: &DiffOptions) -> Result<(DiffSummary, Vec<(DiffKind, Bson)>), AppError> {
    let mut items = Vec::new();
    let s = merge_diff(st(src), st(dst), o, |it| items.push((it.kind, it.key)), |_| Ok(())).await?;
    Ok((s, items))
}

#[tokio::test]
async fn merge_detects_only_src_only_dst_and_changed() {
    let src = vec![doc! {"_id": 1, "a": 1}, doc! {"_id": 2, "a": 2}, doc! {"_id": 4, "a": 4}, doc! {"_id": 5, "a": 5}];
    let dst = vec![doc! {"_id": 2, "a": 2}, doc! {"_id": 3, "a": 3}, doc! {"_id": 4, "a": 40}, doc! {"_id": 6, "a": 6}];
    let (s, items) = run(src, dst, &opts("_id", &[])).await.unwrap();
    assert_eq!(s, DiffSummary { only_src: 2, only_dst: 2, different: 1, same: 1, truncated: false });
    assert_eq!(
        items,
        vec![
            (DiffKind::OnlySrc, Bson::Int32(1)),
            (DiffKind::OnlyDst, Bson::Int32(3)),
            (DiffKind::Different, Bson::Int32(4)),
            (DiffKind::OnlySrc, Bson::Int32(5)),
            (DiffKind::OnlyDst, Bson::Int32(6)),
        ]
    );
}

#[tokio::test]
async fn key_order_in_documents_does_not_count_as_change() {
    let src = vec![doc! {"_id": 1, "a": 1, "b": {"x": 1, "y": [ {"p": 1, "q": 2} ]}}];
    let dst = vec![doc! {"b": {"y": [ {"q": 2, "p": 1} ], "x": 1}, "a": 1, "_id": 1}];
    let (s, items) = run(src, dst, &opts("_id", &[])).await.unwrap();
    assert_eq!((s.same, s.different), (1, 0));
    assert!(items.is_empty());
    // …but array order and value types still do.
    let (s, _) = run(vec![doc! {"_id": 1, "t": [1, 2]}], vec![doc! {"_id": 1, "t": [2, 1]}], &opts("_id", &[])).await.unwrap();
    assert_eq!(s.different, 1);
    let (s, _) = run(vec![doc! {"_id": 1, "n": 5_i32}], vec![doc! {"_id": 1, "n": 5_i64}], &opts("_id", &[])).await.unwrap();
    assert_eq!(s.different, 1);
}

#[tokio::test]
async fn ignored_fields_are_skipped() {
    let src = vec![doc! {"_id": 1, "a": 1, "updatedAt": 10, "meta": {"seen": 1, "v": 1}}];
    let dst = vec![doc! {"_id": 1, "a": 1, "updatedAt": 99, "meta": {"seen": 2, "v": 1}}];
    let (s, _) = run(src.clone(), dst.clone(), &opts("_id", &["updatedAt", "meta.seen"])).await.unwrap();
    assert_eq!((s.same, s.different), (1, 0));
    let (s, _) = run(src, dst, &opts("_id", &["updatedAt"])).await.unwrap();
    assert_eq!((s.same, s.different), (0, 1));
}

#[tokio::test]
async fn truncates_after_cap_but_keeps_counts() {
    let src: Vec<Document> = (0..10).map(|i| doc! {"_id": i, "v": i}).collect();
    let dst: Vec<Document> = (5..15).map(|i| doc! {"_id": i, "v": if i == 7 { 70 } else { i }}).collect();
    let mut o = opts("_id", &[]);
    o.cap = 3;
    let (s, items) = run(src.clone(), dst.clone(), &o).await.unwrap();
    assert_eq!(s, DiffSummary { only_src: 5, only_dst: 5, different: 1, same: 4, truncated: true });
    assert_eq!(items.len(), 3);
    // The real cap.
    let big: Vec<Document> = (0..(MAX_DIFF_KEYS as i64 + 7)).map(|i| doc! {"_id": i}).collect();
    let (s, items) = run(big, vec![], &opts("_id", &[])).await.unwrap();
    assert_eq!(s.only_src, MAX_DIFF_KEYS as u64 + 7);
    assert!(s.truncated);
    assert_eq!(items.len(), MAX_DIFF_KEYS);
    // Exactly at the cap is not truncated.
    let (s, items) = run(src, dst, &DiffOptions { cap: 11, ..opts("_id", &[]) }).await.unwrap();
    assert!(!s.truncated);
    assert_eq!(items.len(), 11);
}

#[tokio::test]
async fn mixed_key_types_pair_in_bson_sort_order() {
    // Server order for _id ascending: MinKey < null < numbers < strings < objects < binData < ObjectId < bool < date < MaxKey.
    let oid = ObjectId::parse_str("65a000000000000000000001").unwrap();
    let date = mongodb::bson::DateTime::from_millis(5);
    let keys = |extra: bool| -> Vec<Bson> {
        let mut v = vec![
            Bson::MinKey,
            Bson::Null,
            Bson::Double(-1.5),
            Bson::Int32(1),
            Bson::Double(1.5),
            Bson::Int64(2),
            Bson::String("a".into()),
            Bson::String("b".into()),
            Bson::Document(doc! {"x": 1}),
            Bson::ObjectId(oid),
            Bson::Boolean(false),
            Bson::Boolean(true),
            Bson::DateTime(date),
            Bson::MaxKey,
        ];
        if extra {
            v.insert(7, Bson::String("ab".into()));
        }
        v
    };
    let src: Vec<Document> = keys(false).into_iter().map(|k| doc! {"_id": k, "v": 1}).collect();
    let dst: Vec<Document> = keys(true).into_iter().map(|k| doc! {"_id": k, "v": 1}).collect();
    let (s, items) = run(src, dst, &opts("_id", &[])).await.unwrap();
    assert_eq!((s.same, s.only_dst, s.only_src, s.different), (14, 1, 0, 0));
    assert_eq!(items, vec![(DiffKind::OnlyDst, Bson::String("ab".into()))]);
    // Numbers pair across int / long / double.
    let (s, _) = run(vec![doc! {"_id": 3_i32, "v": 1}], vec![doc! {"_id": 3_i64, "v": 1}], &opts("_id", &["_id"])).await.unwrap();
    assert_eq!(s.same, 1);
}

#[tokio::test]
async fn out_of_order_or_duplicate_keys_abort_instead_of_mispairing() {
    let e = run(vec![doc! {"_id": 2}, doc! {"_id": 1}], vec![], &opts("_id", &[])).await.unwrap_err();
    assert!(e.to_string().contains("not sorted"), "{e}");
    let e = run(vec![], vec![doc! {"k": 1, "_id": 1}, doc! {"k": 1, "_id": 2}], &opts("k", &[])).await.unwrap_err();
    assert!(e.to_string().contains("Duplicate"), "{e}");
    // int 1 and double 1.0 are the same key to the server, so a side holding both is a duplicate.
    let e = run(vec![doc! {"k": 1, "_id": 1}, doc! {"k": 1.0, "_id": 2}], vec![], &opts("k", &[])).await.unwrap_err();
    assert!(e.to_string().contains("Duplicate"), "{e}");
    let e = run(vec![doc! {"_id": 1}], vec![doc! {"_id": 2}], &opts("k", &[])).await.unwrap_err();
    assert!(e.to_string().contains("no `k`"), "{e}");
    let e = run(vec![doc! {"k": [1, 2]}], vec![], &opts("k", &[])).await.unwrap_err();
    assert!(e.to_string().contains("array"), "{e}");
    let dec: mongodb::bson::Decimal128 = "1.5".parse().unwrap();
    let e = run(vec![doc! {"k": dec}], vec![], &opts("k", &[])).await.unwrap_err();
    assert!(e.to_string().contains("not supported"), "{e}");
}

#[tokio::test]
async fn non_id_key_ignores_id_and_supports_dotted_paths() {
    let src = vec![doc! {"_id": 10, "u": {"email": "a"}, "v": 1}, doc! {"_id": 11, "u": {"email": "b"}, "v": 2}];
    let dst = vec![doc! {"_id": 99, "u": {"email": "a"}, "v": 1}, doc! {"_id": 98, "u": {"email": "b"}, "v": 3}];
    let (s, items) = run(src, dst, &opts("u.email", &[])).await.unwrap();
    assert_eq!((s.same, s.different), (1, 1));
    assert_eq!(items, vec![(DiffKind::Different, Bson::String("b".into()))]);
}

#[tokio::test]
async fn tick_error_cancels_the_merge() {
    let src: Vec<Document> = (0..5000).map(|i| doc! {"_id": i}).collect();
    let r = merge_diff(st(src), st(vec![]), &opts("_id", &[]), |_| {}, |n| if n >= 2000 { Err(AppError::Query("Compare cancelled".into())) } else { Ok(()) }).await;
    assert!(r.unwrap_err().to_string().contains("cancelled"));
}

#[test]
fn numbers_compare_exactly_across_types() {
    use std::cmp::Ordering::*;
    let c = |a: Bson, b: Bson| cmp_key(&a, &b).unwrap();
    assert_eq!(c(Bson::Int64(i64::MAX), Bson::Double(9_223_372_036_854_775_808.0)), Less);
    assert_eq!(c(Bson::Int64(9_007_199_254_740_993), Bson::Double(9_007_199_254_740_992.0)), Greater);
    assert_eq!(c(Bson::Int32(-2), Bson::Double(-1.5)), Less);
    assert_eq!(c(Bson::Double(f64::NAN), Bson::Int32(i32::MIN)), Less);
    assert_eq!(c(Bson::Double(0.0), Bson::Double(-0.0)), Equal);
    assert_eq!(c(Bson::Int32(7), Bson::Int64(7)), Equal);
}

#[derive(Default)]
struct RecordingSink {
    calls: Vec<(&'static str, usize)>,
    inserted: Vec<Document>,
    replaced: Vec<(Bson, Document)>,
    deleted: Vec<Bson>,
}

impl SyncSink for RecordingSink {
    async fn insert(&mut self, docs: Vec<Document>) -> Result<BatchOutcome, AppError> {
        self.calls.push(("insert", docs.len()));
        let n = docs.len() as u64;
        self.inserted.extend(docs);
        Ok(BatchOutcome { applied: n, ..Default::default() })
    }
    async fn replace(&mut self, docs: Vec<(Bson, Document)>) -> Result<BatchOutcome, AppError> {
        self.calls.push(("replace", docs.len()));
        let n = docs.len() as u64;
        self.replaced.extend(docs);
        Ok(BatchOutcome { applied: n, ..Default::default() })
    }
    async fn delete(&mut self, ids: Vec<Bson>) -> Result<BatchOutcome, AppError> {
        self.calls.push(("delete", ids.len()));
        let n = ids.len() as u64;
        self.deleted.extend(ids);
        Ok(BatchOutcome { applied: n, ..Default::default() })
    }
}

const ALL: SyncFlags = SyncFlags { insert_missing: true, replace_different: true, delete_extra: true };

fn sample() -> (Vec<Document>, Vec<Document>) {
    (
        vec![doc! {"_id": 1, "a": 1}, doc! {"_id": 2, "a": 2}, doc! {"_id": 3, "a": 3}, doc! {"_id": 5, "a": 5}],
        vec![doc! {"_id": 2, "a": 2}, doc! {"_id": 3, "a": 30}, doc! {"_id": 4, "a": 4}, doc! {"_id": 6, "a": 6}],
    )
}

async fn sync(src: Vec<Document>, dst: Vec<Document>, key: &str, flags: SyncFlags, dry_run: bool) -> (SyncReport, RecordingSink) {
    let mut sink = RecordingSink::default();
    let join = MergeJoin::new(st(src), st(dst), key, &[]);
    let r = run_sync(join, flags, key == "_id", dry_run, None, &mut sink, |_, _| true).await.unwrap();
    (r, sink)
}

#[tokio::test]
async fn dry_run_writes_nothing() {
    let (src, dst) = sample();
    let (r, sink) = sync(src.clone(), dst.clone(), "_id", ALL, true).await;
    assert!(sink.calls.is_empty(), "{:?}", sink.calls);
    assert!(r.dry_run);
    assert_eq!(r.planned, SyncCounts { insert: 2, replace: 1, delete: 2 });
    assert_eq!(r.applied, SyncCounts::default());
    assert_eq!(r.summary, DiffSummary { only_src: 2, only_dst: 2, different: 1, same: 1, truncated: false });
    // The same plan for real writes exactly what the dry run announced.
    let (r, sink) = sync(src, dst, "_id", ALL, false).await;
    assert!(!r.dry_run);
    assert_eq!(r.applied, SyncCounts { insert: 2, replace: 1, delete: 2 });
    assert_eq!(sink.inserted, vec![doc! {"_id": 1, "a": 1}, doc! {"_id": 5, "a": 5}]);
    assert_eq!(sink.replaced, vec![(Bson::Int32(3), doc! {"_id": 3, "a": 3})]);
    assert_eq!(sink.deleted, vec![Bson::Int32(4), Bson::Int32(6)]);
}

#[tokio::test]
async fn disabled_operations_are_neither_planned_nor_written() {
    let (src, dst) = sample();
    let only_insert = SyncFlags { insert_missing: true, ..Default::default() };
    let (r, sink) = sync(src, dst, "_id", only_insert, false).await;
    assert_eq!(r.planned, SyncCounts { insert: 2, replace: 0, delete: 0 });
    assert_eq!(sink.calls, vec![("insert", 2)]);
}

#[tokio::test]
async fn writes_go_in_batches_of_1000() {
    let src: Vec<Document> = (0..2500).map(|i| doc! {"_id": i}).collect();
    let (r, sink) = sync(src, vec![], "_id", ALL, false).await;
    assert_eq!(sink.calls, vec![("insert", 1000), ("insert", 1000), ("insert", 500)]);
    assert_eq!(r.applied.insert, 2500);
}

#[tokio::test]
async fn non_id_key_replaces_by_destination_id_without_touching_it() {
    let src = vec![doc! {"_id": 10, "k": "a", "v": 1}];
    let dst = vec![doc! {"_id": 99, "k": "a", "v": 2}];
    let (r, sink) = sync(src, dst, "k", ALL, false).await;
    assert_eq!(r.applied.replace, 1);
    assert_eq!(sink.replaced, vec![(Bson::Int32(99), doc! {"k": "a", "v": 1})]);
}

#[tokio::test]
async fn cancel_stops_before_the_next_batch() {
    let src: Vec<Document> = (0..2500).map(|i| doc! {"_id": i}).collect();
    let mut sink = RecordingSink::default();
    let join = MergeJoin::new(st(src), st(vec![]), "_id", &[]);
    let r = run_sync(join, ALL, true, false, None, &mut sink, |read, _| read < 1500).await.unwrap();
    assert!(r.cancelled);
    assert_eq!(sink.calls, vec![("insert", 1000)]);
    assert_eq!(r.applied.insert, 1000);
}

#[tokio::test]
async fn write_errors_are_counted_and_join_errors_mention_what_was_written() {
    struct Failing;
    impl SyncSink for Failing {
        async fn insert(&mut self, docs: Vec<Document>) -> Result<BatchOutcome, AppError> {
            Ok(BatchOutcome { applied: docs.len() as u64 - 1, failed: 1, errors: vec!["E11000".into()] })
        }
        async fn replace(&mut self, _: Vec<(Bson, Document)>) -> Result<BatchOutcome, AppError> { Ok(BatchOutcome::default()) }
        async fn delete(&mut self, _: Vec<Bson>) -> Result<BatchOutcome, AppError> { Ok(BatchOutcome::default()) }
    }
    let src: Vec<Document> = (0..3).map(|i| doc! {"_id": i}).collect();
    let r = run_sync(MergeJoin::new(st(src), st(vec![]), "_id", &[]), ALL, true, false, None, &mut Failing, |_, _| true).await.unwrap();
    assert_eq!((r.applied.insert, r.failed, r.errors.clone()), (2, 1, vec!["E11000".to_string()]));

    let src: Vec<Document> = (0..1001).map(|i| doc! {"_id": i}).chain([doc! {"_id": 0}]).collect();
    let e = run_sync(MergeJoin::new(st(src), st(vec![]), "_id", &[]), ALL, true, false, None, &mut RecordingSink::default(), |_, _| true)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("1000 inserted"), "{e}");
    assert!(e.to_string().contains("Already written"), "{e}");
}

async fn sync_limited(src: Vec<Document>, dst: Vec<Document>, limits: SyncCounts) -> (Result<SyncReport, AppError>, RecordingSink) {
    let mut sink = RecordingSink::default();
    let r = run_sync(MergeJoin::new(st(src), st(dst), "_id", &[]), ALL, true, false, Some(limits), &mut sink, |_, _| true).await;
    (r, sink)
}

#[tokio::test]
async fn deletes_are_capped_when_the_source_shrank_after_the_dry_run() {
    let all: Vec<Document> = (0..10).map(|i| doc! {"_id": i}).collect();
    let mut src = all.clone();
    src.truncate(8);
    let (dry, _) = sync(src, all.clone(), "_id", ALL, true).await;
    assert_eq!(dry.planned, SyncCounts { insert: 0, replace: 0, delete: 2 });
    // The source lost three more documents before the real run.
    let shrunk: Vec<Document> = all[..5].to_vec();
    let (r, sink) = sync_limited(shrunk, all, dry.planned).await;
    let e = r.unwrap_err().to_string();
    assert!(e.contains("changed since the dry run") && e.contains("3 more deletes") && e.contains("run the dry run again"), "{e}");
    assert!(sink.deleted.is_empty(), "nothing deleted past the ceiling: {:?}", sink.deleted);
}

#[tokio::test]
async fn unchanged_dataset_syncs_fully_within_the_dry_run_ceilings() {
    let (src, dst) = sample();
    let (dry, _) = sync(src.clone(), dst.clone(), "_id", ALL, true).await;
    let (r, sink) = sync_limited(src, dst, dry.planned.clone()).await;
    let r = r.unwrap();
    assert_eq!(r.applied, dry.planned);
    assert_eq!((r.skipped, r.failed), (0, 0));
    assert_eq!(sink.calls.len(), 3);
}

#[tokio::test]
async fn ceiling_error_carries_the_written_counts() {
    let src: Vec<Document> = (0..2500).map(|i| doc! {"_id": i}).collect();
    let (r, sink) = sync_limited(src, vec![], SyncCounts { insert: 1500, replace: 0, delete: 0 }).await;
    let e = r.unwrap_err().to_string();
    assert!(e.contains("1000 more inserts") && e.contains("Already written: 1000 inserted, 0 replaced, 0 deleted"), "{e}");
    assert_eq!(sink.calls, vec![("insert", 1000)]);
}

#[tokio::test]
async fn writes_that_neither_apply_nor_fail_are_reported_as_skipped() {
    struct Vanished;
    impl SyncSink for Vanished {
        async fn insert(&mut self, docs: Vec<Document>) -> Result<BatchOutcome, AppError> {
            Ok(BatchOutcome { applied: docs.len() as u64, ..Default::default() })
        }
        // One of the two targets was deleted by someone else meanwhile: matched 1.
        async fn replace(&mut self, _: Vec<(Bson, Document)>) -> Result<BatchOutcome, AppError> {
            Ok(BatchOutcome { applied: 1, ..Default::default() })
        }
        async fn delete(&mut self, _: Vec<Bson>) -> Result<BatchOutcome, AppError> { Ok(BatchOutcome::default()) }
    }
    let src = vec![doc! {"_id": 1, "a": 1}, doc! {"_id": 2, "a": 1}];
    let dst = vec![doc! {"_id": 1, "a": 2}, doc! {"_id": 2, "a": 2}];
    let r = run_sync(MergeJoin::new(st(src), st(dst), "_id", &[]), ALL, true, false, None, &mut Vanished, |_, _| true).await.unwrap();
    assert_eq!((r.applied.replace, r.failed, r.skipped), (1, 0, 1));
}

#[tokio::test]
async fn id_type_change_is_skipped_not_replaced() {
    let src = vec![doc! {"_id": 1_i32, "a": 1}, doc! {"_id": 2, "a": 1}];
    let dst = vec![doc! {"_id": 1_i64, "a": 1}, doc! {"_id": 2, "a": 2}];
    let (dry, _) = sync(src.clone(), dst.clone(), "_id", ALL, true).await;
    assert_eq!((dry.planned.replace, dry.type_conflicts), (1, 1));
    assert!(dry.errors[0].contains("type change — cannot replace in place"), "{:?}", dry.errors);
    let (r, sink) = sync(src, dst, "_id", ALL, false).await;
    assert_eq!(sink.replaced, vec![(Bson::Int32(2), doc! {"_id": 2, "a": 1})]);
    assert_eq!((r.applied.replace, r.type_conflicts, r.failed, r.skipped), (1, 1, 0, 0));
}
