//! ANSI reports returned by an interactive terminal. No remote clipboard/window side effects.
#[derive(Default)]
pub struct TerminalReplies {
    bytes: Vec<u8>,
}
impl TerminalReplies {
    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
    }

    fn push(&mut self, reply: &[u8]) {
        // Never truncate an escape sequence or amplify unbounded output.
        if self.bytes.len() + reply.len() <= 1024 {
            self.bytes.extend_from_slice(reply);
        }
    }
}
impl vt100::Callbacks for TerminalReplies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        if i1.is_some() || i2.is_some() || self.bytes.len() >= 1024 {
            return;
        }
        match (c, params) {
            // Primary Device Attributes (DA1), VT100 without optional capabilities.
            // Some ConPTY versions query their host before the shell draws a prompt.
            ('c', [] | [[0]]) => self.push(b"\x1b[?1;0c"),
            ('n', [[5]]) => self.push(b"\x1b[0n"),
            ('n', [[6]]) => {
                let (y, x) = screen.cursor_position();
                self.push(format!("\x1b[{};{}R", u32::from(y) + 1, u32::from(x) + 1).as_bytes());
            }
            _ => (),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn primary_device_attributes_reply_only_to_a_query() {
        let mut p = vt100::Parser::new_with_callbacks(
            vt100::Parser::DEFAULT_ROWS,
            vt100::Parser::DEFAULT_COLS,
            0,
            TerminalReplies::default(),
        );
        p.process(b"\x1b[");
        assert!(p.callbacks_mut().take().is_empty());
        p.process(b"c\x1b[0c");
        assert_eq!(p.callbacks_mut().take(), b"\x1b[?1;0c\x1b[?1;0c");
        // A report, a secondary query, or a malformed primary query is not DA1.
        p.process(b"\x1b[?1;0c\x1b[>0c\x1b[1c\x1b[0;0c");
        assert!(p.callbacks_mut().take().is_empty());
        p.process(&b"\x1b[c".repeat(500));
        let replies = p.callbacks_mut().take();
        assert_eq!(replies, b"\x1b[?1;0c".repeat(1024 / b"\x1b[?1;0c".len()));
    }

    #[test]
    fn fragmented_cursor_query_reports_rendered_position() {
        let mut p = vt100::Parser::new_with_callbacks(
            vt100::Parser::DEFAULT_ROWS,
            vt100::Parser::DEFAULT_COLS,
            0,
            TerminalReplies::default(),
        );
        p.process(b"\x1b[3;9H\x1b[6");
        assert!(p.callbacks_mut().take().is_empty());
        p.process(b"n\x1b[5n");
        assert_eq!(p.callbacks_mut().take(), b"\x1b[3;9R\x1b[0n");
        p.process(b"\x1b]52;c;?\x07");
        assert!(p.callbacks_mut().take().is_empty());
    }
}
