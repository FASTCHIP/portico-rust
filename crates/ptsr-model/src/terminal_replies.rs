//! ANSI reports returned by an interactive terminal. No remote clipboard/window side effects.
#[derive(Default)]
pub struct TerminalReplies {
    bytes: Vec<u8>,
}
impl TerminalReplies {
    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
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
        if i1.is_some() || i2.is_some() || c != 'n' || self.bytes.len() >= 1024 {
            return;
        }
        match *params {
            [&[5]] => self.bytes.extend_from_slice(b"\x1b[0n"),
            [&[6]] => {
                let (y, x) = screen.cursor_position();
                self.bytes.extend_from_slice(
                    format!("\x1b[{};{}R", u32::from(y) + 1, u32::from(x) + 1).as_bytes(),
                );
            }
            _ => (),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
