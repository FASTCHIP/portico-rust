use portico_model::terminal_replies::TerminalReplies;
use std::num::NonZeroU16;

pub(crate) struct Terminal {
    parser: vt100::Parser<TerminalReplies>,
    size: (u16, u16),
    pub scroll: usize,
    pub mouse: crate::terminal::mouse::SshMouse,
    revision: u64,
    pub(crate) received_bytes: u64,
    /// VT bytes this pane handed to the transport. Typed keys, pasted text and
    /// replies to terminal queries all land here; SFTP and tunnels do not.
    pub(crate) sent_bytes: u64,
    pub find: Option<crate::find::Find>,
}
impl Terminal {
    pub fn new(cols: u16, rows: u16, history: u32) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            parser: vt100::Parser::new_with_callbacks(
                nonzero(rows),
                nonzero(cols),
                history as usize,
                TerminalReplies::default(),
            ),
            size: (cols, rows),
            scroll: 0,
            mouse: Default::default(),
            revision: 0,
            received_bytes: 0,
            sent_bytes: 0,
            find: None,
        }
    }
    /// Count bytes that actually reached the transport for this pane.
    pub fn count_input(&mut self, len: usize) {
        self.sent_bytes = self.sent_bytes.saturating_add(len as u64);
    }
    pub fn process(&mut self, bytes: &[u8]) -> Vec<u8> {
        if !bytes.is_empty() {
            self.revision = self.revision.wrapping_add(1);
        }
        self.received_bytes = self.received_bytes.saturating_add(bytes.len() as u64);
        self.parser.process(bytes);
        self.parser.callbacks_mut().take()
    }
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let size = (cols.max(1), rows.max(1));
        if self.size != size {
            self.parser.set_size(nonzero(size.1), nonzero(size.0));
            self.size = size;
            self.revision = self.revision.wrapping_add(1);
        }
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn screen_mut(&mut self) -> &mut vt100::Screen {
        self.parser.screen_mut()
    }
    pub fn scroll_to(&mut self, row: usize) {
        let s = self.screen();
        let hist = s.scrollback_len();
        let half = usize::from(s.size().0.get()) / 2;
        self.scroll = hist.saturating_sub(row.saturating_sub(half));
        self.apply_scroll();
    }
    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }
    pub fn apply_scroll(&mut self) {
        self.parser.screen_mut().set_scrollback(self.scroll);
        self.scroll = self.parser.screen().scrollback();
    }
}
fn nonzero(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).expect("clamped terminal dimension")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn measured_bytes_belong_to_the_receiving_terminal() {
        let mut a = Terminal::new(80, 24, 0);
        let mut b = Terminal::new(80, 24, 0);
        a.process("Я".as_bytes());
        a.process(b"\x1b[0m");
        b.process(b"x");
        a.resize(100, 30);
        assert_eq!((a.received_bytes, b.received_bytes), (6, 1));
    }
    #[test]
    fn input_bytes_are_counted_per_terminal_and_saturate() {
        let mut a = Terminal::new(80, 24, 0);
        let b = Terminal::new(80, 24, 0);
        a.count_input(3);
        a.count_input(4);
        assert_eq!((a.sent_bytes, b.sent_bytes), (7, 0));
        a.sent_bytes = u64::MAX - 1;
        a.count_input(5);
        assert_eq!(a.sent_bytes, u64::MAX);
    }
    #[test]
    fn split_utf8_and_vt_move_on_actual_screen() {
        let mut term = Terminal::new(20, 5, 1000);
        assert!(term.process(b"first\r\n\x1b[31m\xd0").is_empty());
        assert_eq!(term.process(b"\xaf\x1b[0m\x1b[1;1H!\x1b[6n"), b"\x1b[1;2R");
        assert_eq!(term.screen().cell(0, 0).unwrap().contents(), "!");
        assert_eq!(term.screen().cell(1, 0).unwrap().contents(), "Я");
        assert_eq!(
            term.screen().cell(1, 0).unwrap().fgcolor(),
            vt100::Color::Idx(1)
        );
        term.resize(32, 12);
        assert!(term.screen().cell(11, 31).is_some());
        term.apply_scroll();
        assert_eq!(term.scroll, 0);
    }
}
