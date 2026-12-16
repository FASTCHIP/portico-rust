//! Bounded window-to-controller mailbox. Only the consumer waits for work.
use crate::{Command, PaneId};

#[cfg(test)]
mod tests;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Condvar, Mutex},
};

pub const COMMAND_CAPACITY: usize = 64;
pub const MAX_PANES: usize = 32;
pub const MAX_RDP_INPUT: usize = 255;
pub const MAX_TERMINAL_INPUT: usize = 1024 * 1024;
pub const RDP_INPUT_CANCELLED: (&str, &str) = (
    "Ввод RDP отклонён. Соединение закрыто.",
    "RDP input rejected. Connection closed.",
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubmitError {
    Busy,
    Disconnected,
    InvalidInput,
    PaneClosed,
    RdpCancelled(PaneId),
}

// Only the return value of take/recv: the FIFO stores Commands, not Deliveries.
// Boxing here would allocate on every input event without shrinking the queue.
#[cfg_attr(target_pointer_width = "64", expect(clippy::large_enum_variant))]
#[derive(Debug)]
pub enum Delivery {
    Command(Command),
    Close { pane: PaneId, input_rejected: bool },
    Shutdown,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Pane {
    Opening,
    Live,
    Close(bool),
    Closing,
}

#[derive(Default)]
struct Queue {
    fifo: VecDeque<Command>,
    // Close slots are reserved when opens enter the FIFO, never on cancellation.
    panes: BTreeMap<PaneId, Pane>,
    shutdown: bool,
    disconnected: bool,
}

impl Queue {
    fn cancel(&mut self, pane: PaneId, input_rejected: bool) {
        match self.panes.get_mut(&pane) {
            Some(Pane::Opening) => {
                self.panes.remove(&pane);
            }
            Some(slot @ Pane::Live) => *slot = Pane::Close(input_rejected),
            _ => {}
        }
        // Also removes a queued open, so a close cannot race ahead of an open
        // and accidentally start the cancelled session later.
        self.fifo.retain(|c| target(c) != Some(pane));
    }

    fn take(&mut self) -> Option<Delivery> {
        if self.shutdown {
            return Some(Delivery::Shutdown);
        }
        for (&pane, pending) in &mut self.panes {
            if let Pane::Close(input_rejected) = *pending {
                *pending = Pane::Closing;
                return Some(Delivery::Close {
                    pane,
                    input_rejected,
                });
            }
        }
        let c = self.fifo.pop_front()?;
        if let Some(pane) = opening(&c)
            && let Some(slot @ Pane::Opening) = self.panes.get_mut(&pane)
        {
            *slot = Pane::Live;
        }
        Some(Delivery::Command(c))
    }
}

pub fn opening(c: &Command) -> Option<PaneId> {
    match c {
        Command::OpenLocal { pane, .. }
        | Command::Connect { pane, .. }
        | Command::ConnectChecked { pane, .. }
        | Command::ConnectPrintOnce { pane, .. }
        | Command::ConnectSoundOnce { pane, .. }
        | Command::ConnectAgent { pane, .. }
        | Command::ConnectInteractive { pane, .. } => Some(*pane),
        _ => None,
    }
}

fn target(c: &Command) -> Option<PaneId> {
    match c {
        Command::PlayMacro { pane, .. }
        | Command::AnswerJump { pane, .. }
        | Command::AnswerTrust { pane, .. }
        | Command::AnswerPassword { pane, .. }
        | Command::AnswerInteractive { pane, .. }
        | Command::AnswerKeyFile { pane, .. }
        | Command::RdpInput { pane, .. }
        | Command::StopRdpText { pane }
        | Command::StopRdpDrive { pane }
        | Command::RdpResize { pane, .. }
        | Command::Mux { pane, .. }
        | Command::Input { pane, .. }
        | Command::Resize { pane, .. }
        | Command::LocalTunnel { pane, .. }
        | Command::SocksTunnel { pane, .. }
        | Command::WatchMetrics { pane, .. }
        | Command::ListDir { pane, .. }
        | Command::OpenText { pane, .. }
        | Command::CheckText { pane, .. }
        | Command::SaveText { pane, .. }
        | Command::ForgetText { pane, .. }
        | Command::Upload { pane, .. }
        | Command::Download { pane, .. }
        | Command::PauseTransfer { pane, .. }
        | Command::CancelTransfer { pane, .. }
        | Command::Delete { pane, .. } => Some(*pane),
        _ => opening(c),
    }
}

struct Mailbox {
    capacity: usize,
    queue: Mutex<Queue>,
    wake: Condvar,
}

/// The window owns this endpoint. Dropping it requests priority shutdown.
pub struct CommandSender(Arc<Mailbox>);
pub struct CommandReceiver(Arc<Mailbox>);

pub fn channel(capacity: usize) -> (CommandSender, CommandReceiver) {
    assert!(capacity > 0);
    let shared = Arc::new(Mailbox {
        capacity,
        queue: Mutex::new(Queue {
            fifo: VecDeque::with_capacity(capacity),
            ..Queue::default()
        }),
        wake: Condvar::new(),
    });
    (CommandSender(shared.clone()), CommandReceiver(shared))
}

impl CommandSender {
    /// Never waits for consumer progress or queue capacity. The lock only
    /// protects mailbox bookkeeping, never command execution or event delivery.
    pub fn send(&self, mut command: Command) -> Result<(), SubmitError> {
        let mut q = self.0.queue.lock().unwrap();
        if q.shutdown || q.disconnected {
            return Err(SubmitError::Disconnected);
        }
        if let Command::Close(pane) = command {
            q.cancel(pane, false);
            self.0.wake.notify_one();
            return Ok(());
        }
        let full = q.fifo.len() == self.0.capacity;
        if let Command::AnswerInteractive { pane, answers, .. } = &mut command {
            if !matches!(q.panes.get(pane), Some(Pane::Live)) {
                return Err(SubmitError::PaneClosed);
            }
            if answers.len() > 8
                || answers.iter().any(|a| {
                    a.expose().len() > 4096
                        || a.0.capacity() > 8192
                        || a.expose().chars().any(char::is_control)
                })
            {
                return Err(SubmitError::InvalidInput);
            }
            // Trim only the outer container; do not reallocate or copy any secret string.
            *answers = std::mem::take(answers).into_boxed_slice().into_vec();
        }
        if let Command::RdpInput { pane, events } = &mut command {
            if !matches!(q.panes.get(pane), Some(Pane::Live)) {
                return Err(SubmitError::PaneClosed);
            }
            if full || events.is_empty() || events.len() > MAX_RDP_INPUT {
                q.cancel(*pane, true);
                self.0.wake.notify_one();
                return Err(SubmitError::RdpCancelled(*pane));
            }
            // Do not retain oversized backing allocations for small packets.
            *events = std::mem::take(events).into_boxed_slice().into_vec();
        }
        if let Command::Input { bytes, .. }
        | Command::Mux {
            request: crate::mux::Request::Keys { bytes, .. },
            ..
        } = &mut command
        {
            if bytes.len() > MAX_TERMINAL_INPUT {
                return Err(SubmitError::InvalidInput);
            }
            *bytes = std::mem::take(bytes).into_boxed_slice().into_vec();
        }
        if full {
            return Err(SubmitError::Busy);
        }
        if let Some(pane) = opening(&command) {
            if !q.panes.contains_key(&pane) && q.panes.len() == MAX_PANES + self.0.capacity {
                return Err(SubmitError::Busy);
            }
            q.panes.entry(pane).or_insert(Pane::Opening);
        }
        q.fifo.push_back(command);
        self.0.wake.notify_one();
        Ok(())
    }

    pub fn shutdown(&self) {
        self.0.queue.lock().unwrap().shutdown = true;
        self.0.wake.notify_one();
    }
}

impl Drop for CommandSender {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl CommandReceiver {
    pub fn recv(&self) -> Delivery {
        let mut q = self.0.queue.lock().unwrap();
        loop {
            if let Some(item) = q.take() {
                return item;
            }
            q = self.0.wake.wait(q).unwrap();
        }
    }

    /// Releases the coalescing close slot once no controller route exists.
    pub fn retire(&self, pane: PaneId) {
        self.0.queue.lock().unwrap().panes.remove(&pane);
    }
}

impl Drop for CommandReceiver {
    fn drop(&mut self) {
        let pending = {
            let mut q = self.0.queue.lock().unwrap();
            q.disconnected = true;
            std::mem::take(&mut q.fifo)
        };
        drop(pending);
    }
}
