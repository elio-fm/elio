use crate::file_operations::ArchiveExtractBatchState;
use std::{
    fs,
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

    let mut batch = ArchiveExtractBatchState::new(&[small, big], 0);
    // Removing an archive later must not change the weights: the sizes are
    // read once, when the batch starts.
    let _ = fs::remove_dir_all(&root);
    // Half of the small archive is 5% of the batch, not 25%.
    assert_eq!(batch.batch_percent(50), 5);

    batch.completed_archives += 1;
    assert_eq!(batch.batch_percent(0), 10);
    assert_eq!(batch.batch_percent(50), 55);
    assert_eq!(batch.batch_percent(100), 100);
}
