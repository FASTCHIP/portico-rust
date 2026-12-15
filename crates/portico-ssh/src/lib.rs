//! Interactive SSH and SFTP for explicitly selected, pinned connections.
mod metrics;
mod socks5;
mod transfer;
mod transport;
pub use metrics::{Disk, HostInfo, Memory, Sample};
pub use socks5::{serve_client as serve_socks5_client, serve_socks5};
pub use transfer::{
    Block, CompareClash, CompareRow, CompareSide, CompareVerdict, Directory, Encoding, Entry,
    History, MergeError, OccupiedNames, Progress, ProgressTracker, RefuseReason, Resume,
    SourceState, Speed, SyncLimits, SyncPlan, TextSnapshot, TransferGate, TransferLimits,
    TransferSample, TransferSession, TreeItem, TreeKind, TreeLimits, TreeRefuse, TreeReport,
    TreeScanError, TreeStep, compare_dirs, describe_mode, parse_mode, plan_resume, plan_sync,
    plan_tree, scan_tree, text_blocks, text_conflicts, validate_basename,
};
pub use transport::*;

/// Check the selected directory itself, not just its children. Strip a
/// trailing separator or `/.` before asking for no-follow metadata.
/// This is a point-in-time check, not a handle pinning the directory.
pub fn check_sync_root(root: &std::path::Path) -> std::io::Result<()> {
    check_directory_metadata(&std::fs::symlink_metadata(root.components().as_path())?)
}

fn check_directory_metadata(meta: &std::fs::Metadata) -> std::io::Result<()> {
    if !meta.is_dir() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            // FILE_ATTRIBUTE_REPARSE_POINT also covers junctions.
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
    }
    Ok(())
}
