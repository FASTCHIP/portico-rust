//! Local profile metadata and OS-protected credentials, not an IPC interface.
//! Use a dedicated, user-private local directory.
pub mod adapter;
mod data;
mod storage;
mod store;
mod vault;

pub use data::MetadataExport;
pub use ptsr_model::rdp::RDP_SHARE_DOS_NAME;
pub use store::Store;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid or unsupported store; original files kept")]
    InvalidStore,
    #[error("store files changed outside this instance; reopen before continuing")]
    ChangedOnDisk,
    #[error("store is already open")]
    InUse,
    #[error("store I/O error")]
    Io(#[from] std::io::Error),
    #[error("invalid {0}")]
    InvalidInput(&'static str),
    #[error("store size limit exceeded")]
    Limit,
    #[error("editor draft exceeds the recovery size limit")]
    DraftTooLarge,
    #[error("record changed; confirm deletion again")]
    DeleteTargetChanged,
    #[error("record not found")]
    NotFound,
    #[error("name already exists")]
    DuplicateName,
    #[error("a new explicit password decision is required for this identity")]
    ConsentRequired,
    #[error("revoke the shared RDP folder before changing the destination")]
    RdpShareActive,
    #[error("disable RDP text sharing before changing the destination")]
    RdpTextSharingActive,
    #[error("account username does not match the profile username")]
    AccountMismatch,
    #[error("transport destination does not match the saved profile")]
    DestinationMismatch,
    #[error("no eligible saved password")]
    NoPassword,
    #[error("protected OS credential storage unavailable")]
    VaultUnavailable,
    #[error("saved credential could not be verified and unlocked; original files kept")]
    CredentialLocked,
    #[error("the existing SSH host key is different; pin not changed")]
    PinConflict,
}
