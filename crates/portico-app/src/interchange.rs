//! File previews are frozen in-process, single-use, and never confer network trust.
use crate::routing::{Bus, SharedStore, guard};
use anyhow::{Result, bail};
use portico_model::{
    Event,
    interchange::{Destination, Operation, ResultEvent as Outcome, Row, Source},
};
use portico_profiles::adapter::{self, ExportFormat, ImportFormat, ImportPreview};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::{runtime::Runtime, sync::Semaphore};
#[derive(Default)]
struct Cache {
    highest: u64,
    current: Option<u64>,
    preview: Option<ImportPreview>,
}
pub(super) struct Importer {
    cache: Arc<Mutex<Cache>>,
    capacity: Arc<Semaphore>,
}
impl Default for Importer {
    fn default() -> Self {
        Self {
            cache: Arc::new(Mutex::new(Cache::default())),
            capacity: Arc::new(Semaphore::new(2)),
        }
    }
}
fn local(path: &Path) -> bool {
    if !path.is_absolute() || path.file_name().is_none() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_)))
    }
    #[cfg(not(windows))]
    {
        true
    }
}
fn error(bus: &Bus, request: u64, message: impl ToString) -> Result<()> {
    bus.send(Event::Interchange(Outcome::Rejected {
        request,
        message: message.to_string(),
    }))
}
impl Importer {
    fn begin(&self, request: u64) -> Result<()> {
        let mut c = guard(&self.cache)?;
        if request <= c.highest {
            bail!("Устаревший запрос / Stale request");
        }
        c.highest = request;
        c.current = Some(request);
        c.preview = None;
        Ok(())
    }
    pub fn handle(
        &self,
        rt: &Runtime,
        bus: &Bus,
        store: &SharedStore,
        op: Operation,
    ) -> Result<()> {
        match op {
            Operation::Cancel { request } => {
                let mut c = guard(&self.cache)?;
                if c.current == Some(request) {
                    c.current = None;
                    c.preview = None;
                }
                Ok(())
            }
            Operation::Preview {
                request,
                path,
                format,
            } => {
                if let Err(e) = self.begin(request) {
                    return error(bus, request, e);
                }
                if !local(&path) {
                    return error(
                        bus,
                        request,
                        "Требуется локальный файл / Select a local file",
                    );
                }
                let Ok(permit) = self.capacity.clone().try_acquire_owned() else {
                    return error(
                        bus,
                        request,
                        "Предпросмотр уже выполняется / Preview is busy",
                    );
                };
                let cache = self.cache.clone();
                let events = bus.clone();
                rt.spawn_blocking(move || {
                    let _bound = permit;
                    let mode = match format {
                        Source::NativeJson => ImportFormat::NativeJson,
                        Source::PorticoJson => ImportFormat::PorticoJson,
                        Source::MobaBookmarks => ImportFormat::MobaBookmarks,
                        Source::PuttyReg => ImportFormat::PuttyReg,
                    };
                    let result = adapter::preview_import_file(&path, mode);
                    let outcome = {
                        let Ok(mut c) = cache.lock() else {
                            return;
                        };
                        if c.current != Some(request) {
                            return;
                        }
                        match result {
                            Err(e) => {
                                c.current = None;
                                Outcome::Rejected {
                                    request,
                                    message: e.to_string(),
                                }
                            }
                            Ok(p) => {
                                let rows = p
                                    .rows()
                                    .iter()
                                    .map(|r| Row {
                                        name: r.name.clone(),
                                        folder: r.folder.clone(),
                                        protocol: r.protocol,
                                        host: r.host.clone(),
                                        port: r.port,
                                        username: r.username.clone(),
                                    })
                                    .collect();
                                let outcome = Outcome::Preview {
                                    request,
                                    rows,
                                    folders: p.source_folders().len(),
                                    skipped: p.skipped(),
                                };
                                c.preview = Some(p);
                                outcome
                            }
                        }
                    };
                    let _ = events.send(Event::Interchange(outcome));
                });
                Ok(())
            }
            Operation::Apply {
                request,
                selected,
                include_folders,
            } => {
                let preview = {
                    let mut c = guard(&self.cache)?;
                    if c.current == Some(request) && c.preview.is_some() {
                        c.current = None;
                        c.preview.take()
                    } else {
                        None
                    }
                };
                let Some(p) = preview else {
                    return error(
                        bus,
                        request,
                        "Предпросмотр закрыт или ещё не готов / No matching ready preview",
                    );
                };
                let (added, snap) = {
                    let mut s = guard(store)?;
                    match s.apply_import_preview(&p, &selected, include_folders) {
                        Ok(n) => (n, s.snapshot()),
                        Err(e) => return error(bus, request, e),
                    }
                };
                bus.send(Event::Snapshot(snap))?;
                bus.send(Event::Interchange(Outcome::Applied { request, added }))
            }
            Operation::Export {
                request,
                path,
                format,
            } => {
                if let Err(e) = self.begin(request) {
                    return error(bus, request, e);
                }
                if !local(&path) {
                    return error(
                        bus,
                        request,
                        "Требуется новый локальный файл / Select a new local file",
                    );
                }
                let format = match format {
                    Destination::NativeJson => ExportFormat::NativeJson,
                    Destination::PorticoJson => ExportFormat::PorticoJson,
                };
                let res = guard(store)?.export_metadata_file(&path, format);
                {
                    let mut c = guard(&self.cache)?;
                    c.current = None;
                }
                match res {
                    Ok(()) => bus.send(Event::Interchange(Outcome::Exported { request })),
                    Err(e) => error(bus, request, e),
                }
            }
        }
    }
}
