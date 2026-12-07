//! Naming-convention-only GridFS bucket detection. Port of `gridfsBucket.ts`.
//!
//! `<prefix>.files` is a bucket's file list when its sibling `<prefix>.chunks` exists, or (the driver
//! creates `.chunks` lazily) when the caller has checked that `<prefix>.files` is empty.

/// The bucket prefix of `coll_name`, or `None`. `files_is_empty` must come from an actual count
/// check; pass `false` when it hasn't been done.
pub fn detect_gridfs_bucket<S: AsRef<str>>(collections: &[S], coll_name: &str, files_is_empty: bool) -> Option<String> {
    let prefix = coll_name.strip_suffix(".files").filter(|p| !p.is_empty())?;
    let chunks = format!("{prefix}.chunks");
    (collections.iter().any(|c| c.as_ref() == chunks) || files_is_empty).then(|| prefix.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(colls: &[&str], name: &str) -> Option<String> {
        detect_gridfs_bucket(colls, name, false)
    }

    #[test]
    fn default_and_custom_buckets() {
        assert_eq!(d(&["fs.files", "fs.chunks", "other"], "fs.files").as_deref(), Some("fs"));
        assert_eq!(d(&["photos.files", "photos.chunks"], "photos.files").as_deref(), Some("photos"));
        assert_eq!(d(&["my.bucket.files", "my.bucket.chunks"], "my.bucket.files").as_deref(), Some("my.bucket"));
    }

    #[test]
    fn missing_siblings_and_non_files_names() {
        assert_eq!(d(&["fs.files"], "fs.files"), None);
        assert_eq!(d(&["fs.chunks"], "fs.chunks"), None);
        assert_eq!(d(&["fs.files", "fs.chunks"], "fs.chunks"), None);
        assert_eq!(d(&["userfiles", "userfiles.chunks"], "userfiles"), None);
        assert_eq!(d(&[".files", ".chunks"], ".files"), None);
    }

    #[test]
    fn empty_bucket_relaxation() {
        assert_eq!(detect_gridfs_bucket(&["fs.files"], "fs.files", false), None);
        assert_eq!(detect_gridfs_bucket(&["fs.files"], "fs.files", true).as_deref(), Some("fs"));
        assert_eq!(detect_gridfs_bucket(&["fs.files", "fs.chunks"], "fs.files", false).as_deref(), Some("fs"));
        assert_eq!(detect_gridfs_bucket(&["orders.files"], "orders.files", false), None);
    }
}
