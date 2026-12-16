//! One explicitly granted, opaque print job. No paths, devices or OS spooler.
use super::rdpdr::{
    STATUS_INVALID_HANDLE, STATUS_INVALID_PARAMETER, STATUS_QUOTA_EXCEEDED, STATUS_SUCCESS,
    STATUS_UNSUCCESSFUL,
};
use ptsr_model::rdp::rdpdr::{self, DeviceAnnounce};

pub(super) const DEVICE: u32 = 2;
const FILE: u32 = 1;
const LIMIT: usize = 1024 * 1024;

/// Synchronous, nonblocking acceptance of one complete job (at most 1 MiB).
/// Return false without publishing anything if the receiver is full or closed.
pub trait PrintSink: Send + Sync {
    fn accept(&mut self, job: &[u8]) -> bool;
}

pub(super) fn announce() -> DeviceAnnounce {
    let driver = "Generic / Text Only\0";
    let name = "PTSR Memory\0";
    let mut device_data = Vec::new();
    // Unicode, not default, no cached data. Lengths include UTF-16 terminators.
    let bytes = |s: &str| (s.encode_utf16().count() * 2) as u32;
    for value in [0, 0, 0, bytes(driver), bytes(name), 0] {
        device_data.extend_from_slice(&value.to_le_bytes());
    }
    for unit in driver.encode_utf16().chain(name.encode_utf16()) {
        device_data.extend_from_slice(&unit.to_le_bytes());
    }
    DeviceAnnounce {
        device_type: rdpdr::DTYP_PRINT,
        device_id: DEVICE,
        preferred_dos_name: *b"PRN1\0\0\0\0",
        device_data,
    }
}

enum Job {
    Available,
    Open(Vec<u8>),
    Spent,
}
pub(super) struct Printer {
    sink: Box<dyn PrintSink>,
    confirmed: bool,
    job: Job,
}
impl Printer {
    pub(super) fn new(sink: Box<dyn PrintSink>) -> Self {
        Self {
            sink,
            confirmed: false,
            job: Job::Available,
        }
    }
    pub(super) fn confirm(&mut self, accepted: bool) {
        self.confirmed = accepted;
        if !accepted && matches!(self.job, Job::Open(_)) {
            self.job = Job::Spent;
        }
    }
    pub(super) fn service(
        &mut self,
        major: u32,
        minor: u32,
        file: u32,
        body: &[u8],
    ) -> (u32, Vec<u8>) {
        let error = |s| (s, vec![0; 5]);
        if !self.confirmed {
            return error(STATUS_INVALID_HANDLE);
        }
        if major == rdpdr::IRP_CREATE {
            if file != 0 || minor != 0 || !matches!(self.job, Job::Available) {
                return error(STATUS_INVALID_HANDLE);
            }
            if body.len() > 34
                || !rdpdr::parse_file_open(body)
                    .is_ok_and(|open| matches!(open.path.as_slice(), [] | [0, 0]))
            {
                return error(STATUS_INVALID_PARAMETER);
            }
            self.job = Job::Open(Vec::new());
            let mut out = FILE.to_le_bytes().to_vec();
            out.push(0);
            return (STATUS_SUCCESS, out);
        }
        if file != FILE || !matches!(major, rdpdr::IRP_WRITE | rdpdr::IRP_CLOSE) {
            return error(STATUS_INVALID_HANDLE);
        }
        // Consume on every failed write/close: a later CLOSE must never commit a prefix.
        let Job::Open(mut job) = std::mem::replace(&mut self.job, Job::Spent) else {
            return error(STATUS_INVALID_HANDLE);
        };
        if minor != 0 {
            return error(STATUS_INVALID_PARAMETER);
        }
        if major == rdpdr::IRP_CLOSE {
            if body.len() != 32 || job.is_empty() {
                return error(STATUS_INVALID_PARAMETER);
            }
            return (
                if self.sink.accept(&job) {
                    STATUS_SUCCESS
                } else {
                    STATUS_UNSUCCESSFUL
                },
                vec![0; 5],
            );
        }
        let Some((header, data)) = body.split_at_checked(32) else {
            return error(STATUS_INVALID_PARAMETER);
        };
        if header[..4] != (data.len() as u32).to_le_bytes()
            || header[4..12] != (job.len() as u64).to_le_bytes()
            || data.is_empty()
        {
            return error(STATUS_INVALID_PARAMETER);
        }
        if data.len() > LIMIT - job.len() {
            return error(STATUS_QUOTA_EXCEEDED);
        }
        job.extend_from_slice(data);
        self.job = Job::Open(job);
        // FreeRDP's server callback checks Length bytes after the padding.
        let mut out = header[..4].to_vec();
        out.push(0);
        out.extend_from_slice(data);
        (STATUS_SUCCESS, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Counter(Arc<AtomicUsize>);
    impl PrintSink for Counter {
        fn accept(&mut self, job: &[u8]) -> bool {
            assert_eq!(job.len(), LIMIT);
            self.0.fetch_add(1, Ordering::Relaxed);
            true
        }
    }
    fn write(offset: usize, n: usize) -> Vec<u8> {
        let mut b = vec![0; 32 + n];
        b[..4].copy_from_slice(&(n as u32).to_le_bytes());
        b[4..12].copy_from_slice(&(offset as u64).to_le_bytes());
        b
    }
    #[test]
    fn printer_no_prefix_after_failed_write_or_restart() {
        let calls = Arc::new(AtomicUsize::new(0));
        for case in 0..4 {
            let mut p = Printer::new(Box::new(Counter(calls.clone())));
            assert_eq!(
                p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0,
                STATUS_INVALID_HANDLE
            );
            p.confirm(true);
            assert_eq!(p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0, 0);
            assert_eq!(p.service(rdpdr::IRP_WRITE, 0, FILE, &write(0, LIMIT)).0, 0);
            match case {
                0 => assert_eq!(
                    p.service(rdpdr::IRP_WRITE, 0, FILE, &write(LIMIT, 1)).0,
                    STATUS_QUOTA_EXCEEDED
                ),
                1 => assert_eq!(
                    p.service(rdpdr::IRP_WRITE, 0, FILE, &[0; 31]).0,
                    STATUS_INVALID_PARAMETER
                ),
                2 => assert_eq!(
                    p.service(rdpdr::IRP_WRITE, 0, FILE, &write(0, 1)).0,
                    STATUS_INVALID_PARAMETER
                ),
                _ => {
                    p.confirm(false);
                    p.confirm(true);
                }
            }
            assert_eq!(
                p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0,
                STATUS_INVALID_HANDLE
            );
            assert_eq!(
                p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0,
                STATUS_INVALID_HANDLE
            );
        }
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
    #[test]
    fn printer_limit_once_only_on_close() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut p = Printer::new(Box::new(Counter(calls.clone())));
        p.confirm(true);
        assert_eq!(p.service(rdpdr::IRP_CREATE, 0, 0, &[0; 32]).0, 0);
        assert_eq!(p.service(rdpdr::IRP_WRITE, 0, FILE, &write(0, LIMIT)).0, 0);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0, 0);
        assert_eq!(
            p.service(rdpdr::IRP_CLOSE, 0, FILE, &[0; 32]).0,
            STATUS_INVALID_HANDLE
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
}
