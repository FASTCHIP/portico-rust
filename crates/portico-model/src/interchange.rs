//! Explicit file interchange actions. The desktop receives only approved profile metadata.
use crate::Protocol;
use std::path::PathBuf;
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum Source {
    #[default]
    PorticoJson,
    NativeJson,
    MobaBookmarks,
    PuttyReg,
}
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum Destination {
    #[default]
    PorticoJson,
    NativeJson,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    pub name: String,
    pub folder: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub username: String,
}
pub enum Operation {
    Preview {
        request: u64,
        path: PathBuf,
        format: Source,
    },
    Apply {
        request: u64,
        selected: Vec<usize>,
        include_folders: bool,
    },
    Cancel {
        request: u64,
    },
    Export {
        request: u64,
        path: PathBuf,
        format: Destination,
    },
}
#[derive(Debug)]
pub enum ResultEvent {
    Preview {
        request: u64,
        rows: Vec<Row>,
        folders: usize,
        skipped: usize,
    },
    Applied {
        request: u64,
        added: usize,
    },
    Exported {
        request: u64,
    },
    Rejected {
        request: u64,
        message: String,
    },
}
impl ResultEvent {
    pub fn request(&self) -> u64 {
        match self {
            Self::Preview { request, .. }
            | Self::Applied { request, .. }
            | Self::Exported { request }
            | Self::Rejected { request, .. } => *request,
        }
    }
}
