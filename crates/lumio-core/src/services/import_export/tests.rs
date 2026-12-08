use super::export::{finish_json_array, write_json_array_element};
use super::*;
use crate::error::AppError;

use mongodb::bson::doc;
use mongodb::error::IndexedWriteError;

#[test]
fn empty_filter_uses_estimated_count() {
    assert_eq!(count_strategy(&doc! {}), CountStrategy::Estimated);
}

#[test]
fn real_filter_uses_exact_count() {
    assert_eq!(count_strategy(&doc! { "status": "active" }), CountStrategy::Exact);
}

#[test]
fn unknown_total_serializes_as_null() {
    let v = serde_json::to_value(ExportProgress { done: 3, total: None }).unwrap();
    assert_eq!(v, serde_json::json!({ "done": 3, "total": null }));
}

fn write_error(index: usize, message: &str) -> IndexedWriteError {
    serde_json::from_str(&format!(r#"{{"index":{index},"code":11000,"errmsg":"{message}"}}"#)).unwrap()
}

#[test]
fn insert_mode_deserializes_from_camel_case_wire_values() {
    assert_eq!(serde_json::from_str::<InsertMode>("\"skipDuplicates\"").unwrap(), InsertMode::SkipDuplicates);
    assert_eq!(serde_json::from_str::<InsertMode>("\"upsertById\"").unwrap(), InsertMode::UpsertById);
    assert_eq!(serde_json::from_str::<InsertMode>("\"stopOnFirstError\"").unwrap(), InsertMode::StopOnFirstError);
}

#[test]
fn apply_unordered_write_errors_remaps_batch_index_to_the_original_raw_index() {
    // Unordered writes: the server attempts every document in the batch regardless of an
    // earlier one failing, so "inserted" = batch_len - error_count holds.
    let we = vec![write_error(1, "E11000 duplicate key")];
    let raw_idx = vec![10, 11, 12]; // this batch's 3 docs came from file rows 10, 11, 12
    let mut inserted = 0u64;
    let mut errors = Vec::new();
    apply_unordered_write_errors(&we, &raw_idx, 3, &mut inserted, &mut errors);
    assert_eq!(inserted, 2);
    assert_eq!(errors, vec!["doc#11: E11000 duplicate key".to_string()]);
}

#[test]
fn apply_unordered_write_errors_handles_multiple_failures_in_one_batch() {
    let we = vec![write_error(0, "dup a"), write_error(2, "dup c")];
    let raw_idx = vec![5, 6, 7];
    let mut inserted = 0u64;
    let mut errors = Vec::new();
    apply_unordered_write_errors(&we, &raw_idx, 3, &mut inserted, &mut errors);
    assert_eq!(inserted, 1);
    assert_eq!(errors, vec!["doc#5: dup a".to_string(), "doc#7: dup c".to_string()]);
}

#[test]
fn apply_ordered_write_error_only_counts_documents_strictly_before_the_failing_index() {
    // Ordered write: the server stops at the first failure, so index 2 failing means exactly
    // 2 documents (index 0, 1) actually landed — not batch_len - 1.
    let we = write_error(2, "E11000 duplicate key");
    let raw_idx = vec![100, 101, 102, 103]; // batch had 4 docs; only 3 were attempted before the stop
    let mut inserted = 0u64;
    let mut errors = Vec::new();
    apply_ordered_write_error(&we, &raw_idx, &mut inserted, &mut errors);
    assert_eq!(inserted, 2);
    assert_eq!(errors, vec!["doc#102: E11000 duplicate key".to_string()]);
}

#[test]
fn apply_ordered_write_error_handles_the_first_document_failing_immediately() {
    let we = write_error(0, "bad doc");
    let raw_idx = vec![7, 8, 9];
    let mut inserted = 0u64;
    let mut errors = Vec::new();
    apply_ordered_write_error(&we, &raw_idx, &mut inserted, &mut errors);
    assert_eq!(inserted, 0);
    assert_eq!(errors, vec!["doc#7: bad doc".to_string()]);
}

#[test]
fn summarize_import_no_errors() {
    let r = summarize_import(3, vec![]);
    assert_eq!(r.inserted, 3);
    assert_eq!(r.failed, 0);
    assert!(r.errors.is_empty());
}

#[test]
fn summarize_import_truncates_to_max() {
    let errs: Vec<String> = (0..7).map(|i| format!("e{i}")).collect();
    let r = summarize_import(2, errs);
    assert_eq!(r.inserted, 2);
    assert_eq!(r.failed, 7);
    assert_eq!(r.errors.len(), MAX_IMPORT_ERRORS);
    assert_eq!(r.errors[0], "e0");
}

#[test]
fn write_text_file_creates_dirs_and_writes() {
    let dir = std::env::temp_dir().join("lumiong_test_export_write");
    let path = dir.join("nested").join("out.json");
    let _ = std::fs::remove_dir_all(&dir);
    write_text_file(path.to_string_lossy().to_string(), "hello world".into()).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello world");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn write_base64_file_decodes_and_rejects_garbage() {
    let dir = std::env::temp_dir().join("lumiong_test_write_b64");
    let path = dir.join("out.bin");
    let _ = std::fs::remove_dir_all(&dir);
    write_base64_file(path.to_string_lossy().to_string(), "aGk=".into()).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"hi");
    assert!(write_base64_file(path.to_string_lossy().to_string(), "!!".into()).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn list_dir_files_lists_only_direct_files_sorted() {
    let dir = std::env::temp_dir().join("lumiong_test_list_dir_files");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("b.bson"), b"").unwrap();
    std::fs::write(dir.join("a.json"), b"").unwrap();
    std::fs::write(dir.join("sub").join("c.json"), b"").unwrap();
    let names: Vec<String> = list_dir_files(dir.to_string_lossy().into_owned())
        .unwrap()
        .iter()
        .map(|p| std::path::Path::new(p).file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["a.json", "b.bson"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_file_size_returns_the_files_byte_length() {
    let dir = std::env::temp_dir().join("lumiong_test_import_file_size");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("data.json");
    std::fs::write(&path, b"0123456789").unwrap();
    let size = import_file_size(path.to_string_lossy().to_string()).unwrap();
    assert_eq!(size, 10);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_file_size_reports_io_error_for_a_missing_path() {
    let dir = std::env::temp_dir().join("lumiong_test_import_file_size_missing");
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("nope.json");
    assert!(matches!(
        import_file_size(path.to_string_lossy().to_string()),
        Err(AppError::Io(_))
    ));
}

#[test]
fn read_text_file_if_exists_returns_none_for_a_missing_path() {
    let dir = std::env::temp_dir().join("lumiong_test_read_if_exists_missing");
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("nope.metadata.json");
    assert_eq!(
        read_text_file_if_exists(path.to_string_lossy().to_string()).unwrap(),
        None
    );
}

#[test]
fn read_text_file_if_exists_returns_contents_when_present() {
    let dir = std::env::temp_dir().join("lumiong_test_read_if_exists_present");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.metadata.json");
    std::fs::write(&path, "{}").unwrap();
    assert_eq!(
        read_text_file_if_exists(path.to_string_lossy().to_string()).unwrap(),
        Some("{}".to_string())
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn json_array_framing_roundtrips() {
    fn frame(docs: &[&str]) -> String {
        let mut buf: Vec<u8> = Vec::new();
        for (i, d) in docs.iter().enumerate() {
            write_json_array_element(&mut buf, d, i == 0).unwrap();
        }
        finish_json_array(&mut buf, !docs.is_empty()).unwrap();
        String::from_utf8(buf).unwrap()
    }
    assert_eq!(frame(&[]), "[]");
    assert_eq!(frame(&["{\"a\":1}"]), "[\n{\"a\":1}\n]");
    assert_eq!(frame(&["{\"a\":1}", "{\"b\":2}"]), "[\n{\"a\":1},\n{\"b\":2}\n]");
    // shipped framing must be valid JSON
    for case in [frame(&[]), frame(&["{\"a\":1}"]), frame(&["{\"a\":1}", "{\"b\":2}"])] {
        serde_json::from_str::<serde_json::Value>(&case).unwrap();
    }
}
