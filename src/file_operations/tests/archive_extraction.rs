use crate::file_operations::ArchiveExtractBatchState;
use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn batch_percentage_weighs_archives_by_size() {
    let root = std::env::temp_dir().join(format!(
        "elio-batch-percent-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let small = root.join("small.zip");
    let big = root.join("big.zip");
    fs::write(&small, vec![0; 100]).unwrap();
    fs::write(&big, vec![0; 900]).unwrap();

    let mut batch = ArchiveExtractBatchState::new(2, 0);
    let remaining: Vec<PathBuf> = vec![small.clone(), big.clone()];
    // Half of the small archive is 5% of the batch, not 25%.
    assert_eq!(batch.batch_percent(&remaining, 100, 50), 5);

    batch.add_finished_archive(&small);
    batch.completed_archives += 1;
    let remaining = vec![big];
    assert_eq!(batch.batch_percent(&remaining, 900, 0), 10);
    assert_eq!(batch.batch_percent(&remaining, 900, 50), 55);
    assert_eq!(batch.batch_percent(&remaining, 900, 100), 100);

    let _ = fs::remove_dir_all(root);
}
