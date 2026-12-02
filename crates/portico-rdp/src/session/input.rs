use ironrdp_core::{WriteBuf, encode_vec};
use ironrdp_pdu::input::fast_path::{FastPathInput, FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
use ironrdp_pdu::input::{InputEvent, InputEventPdu, ScanCodePdu, UnicodePdu, scan_code, unicode};
use ironrdp_pdu::rdp::headers::{ShareDataPdu, encode_share_data};
use portico_model::rdp::{Button, Input};

use super::Failure;

const MAX_INPUTS: usize = 256;
const MAX_WIRE_EVENTS: usize = 512;

pub(super) struct Encoder {
    pub(super) fast_path: bool,
    pub(super) user_channel: u16,
    pub(super) io_channel: u16,
    pub(super) share_id: u32,
}

impl Encoder {
    pub(super) fn frames(
        &self,
        size: (u16, u16),
        inputs: &[Input],
    ) -> Result<Vec<Vec<u8>>, Failure> {
        let events = events(size, inputs)?;
        let mut frames = Vec::new();
        for chunk in events.chunks(FastPathInput::MAX_EVENTS) {
            let frame = if self.fast_path {
                let pdu = FastPathInput::new(chunk.to_vec()).map_err(|_| Failure::Input)?;
                encode_vec(&pdu).map_err(|_| Failure::Input)?
            } else {
                let mut out = WriteBuf::new();
                let input = InputEventPdu(chunk.iter().copied().map(slow_path).collect());
                encode_share_data(
                    self.user_channel,
                    self.io_channel,
                    self.share_id,
                    ShareDataPdu::Input(input),
                    &mut out,
                )
                .map_err(|_| Failure::Input)?;
                out.into_inner()
            };
            frames.push(frame);
        }
        Ok(frames)
    }
}

fn events(
    (width, height): (u16, u16),
    inputs: &[Input],
) -> Result<Vec<FastPathInputEvent>, Failure> {
    use FastPathInputEvent as Event;
    if inputs.len() > MAX_INPUTS {
        return Err(Failure::Input);
    }
    let mut out = Vec::with_capacity(inputs.len());
    let within = |x, y| {
        if x < width && y < height {
            Ok(())
        } else {
            Err(Failure::Input)
        }
    };
    let mouse = |flags, units, x, y| {
        Event::MouseEvent(MousePdu {
            flags,
            number_of_wheel_rotation_units: units,
            x_position: x,
            y_position: y,
        })
    };
    for input in inputs {
        let flags = |down| {
            if down {
                KeyboardFlags::empty()
            } else {
                KeyboardFlags::RELEASE
            }
        };
        let event = match *input {
            Input::Key {
                code,
                extended,
                down,
            } => Event::KeyboardEvent(
                flags(down)
                    | if extended {
                        KeyboardFlags::EXTENDED
                    } else {
                        KeyboardFlags::empty()
                    },
                code,
            ),
            Input::Unicode { unit, down } => Event::UnicodeKeyboardEvent(flags(down), unit),
            Input::Move { x, y } => {
                within(x, y)?;
                mouse(PointerFlags::MOVE, 0, x, y)
            }
            Input::Button { which, down, x, y } => {
                within(x, y)?;
                let button = match which {
                    Button::Left => PointerFlags::LEFT_BUTTON,
                    Button::Right => PointerFlags::RIGHT_BUTTON,
                    Button::Middle => PointerFlags::MIDDLE_BUTTON_OR_WHEEL,
                };
                mouse(
                    button
                        | if down {
                            PointerFlags::DOWN
                        } else {
                            PointerFlags::empty()
                        },
                    0,
                    x,
                    y,
                )
            }
            Input::Wheel {
                horizontal,
                mut delta,
                x,
                y,
            } => {
                within(x, y)?;
                if delta == 0 {
                    continue;
                }
                // Servers ignore coordinates on a wheel PDU. Move first, even
                // if the input batch does not contain a separate pointer event.
                push(&mut out, mouse(PointerFlags::MOVE, 0, x, y))?;
                let flag = if horizontal {
                    PointerFlags::HORIZONTAL_WHEEL
                } else {
                    PointerFlags::VERTICAL_WHEEL
                };
                while delta != 0 {
                    let units = delta.clamp(
                        *MousePdu::WHEEL_ROTATION_RANGE.start(),
                        *MousePdu::WHEEL_ROTATION_RANGE.end(),
                    );
                    push(&mut out, mouse(flag, units, 0, 0))?;
                    delta -= units;
                }
                continue;
            }
        };
        push(&mut out, event)?;
    }
    Ok(out)
}

fn push(out: &mut Vec<FastPathInputEvent>, item: FastPathInputEvent) -> Result<(), Failure> {
    if out.len() >= MAX_WIRE_EVENTS {
        return Err(Failure::Input);
    }
    out.push(item);
    Ok(())
}

fn slow_path(event: FastPathInputEvent) -> InputEvent {
    match event {
        FastPathInputEvent::KeyboardEvent(flags, key_code) => {
            let mut slow = if flags.contains(KeyboardFlags::RELEASE) {
                scan_code::KeyboardFlags::RELEASE
            } else {
                scan_code::KeyboardFlags::DOWN
            };
            slow.set(
                scan_code::KeyboardFlags::EXTENDED,
                flags.contains(KeyboardFlags::EXTENDED),
            );
            InputEvent::ScanCode(ScanCodePdu {
                flags: slow,
                key_code: u16::from(key_code),
            })
        }
        FastPathInputEvent::UnicodeKeyboardEvent(flags, unicode_code) => {
            InputEvent::Unicode(UnicodePdu {
                flags: if flags.contains(KeyboardFlags::RELEASE) {
                    unicode::KeyboardFlags::RELEASE
                } else {
                    unicode::KeyboardFlags::empty()
                },
                unicode_code,
            })
        }
        FastPathInputEvent::MouseEvent(pdu) => InputEvent::Mouse(pdu),
        _ => unreachable!("only keyboard and absolute pointer events are constructed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_core::decode;

    #[test]
    fn key_button_and_wheel_bytes_preserve_order_and_direction() {
        let encoder = Encoder {
            fast_path: true,
            io_channel: 1003,
            user_channel: 1009,
            share_id: 0x103ea,
        };
        let inputs = [
            Input::Key {
                code: 30,
                extended: true,
                down: true,
            },
            Input::Key {
                code: 30,
                extended: true,
                down: false,
            },
            Input::Unicode {
                unit: 0x416,
                down: false,
            },
            Input::Button {
                which: Button::Left,
                down: true,
                x: 37,
                y: 45,
            },
            Input::Button {
                which: Button::Left,
                down: false,
                x: 37,
                y: 45,
            },
            Input::Wheel {
                horizontal: false,
                delta: 120,
                x: 37,
                y: 45,
            },
            Input::Wheel {
                horizontal: true,
                delta: -120,
                x: 38,
                y: 46,
            },
        ];
        let frames = encoder.frames((1024, 768), &inputs).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(
            &frames[0][2..],
            &[
                0x02, 30, 0x03, 30, 0x81, 0x16, 0x04, 0x20, 0, 0x90, 37, 0, 45, 0, 0x20, 0, 0x10,
                37, 0, 45, 0, 0x20, 0, 8, 37, 0, 45, 0, 0x20, 0x78, 2, 0, 0, 0, 0, 0x20, 0, 8, 38,
                0, 46, 0, 0x20, 0x88, 5, 0, 0, 0, 0
            ],
        );
        decode::<FastPathInput>(&frames[0]).unwrap();
        let slow = Encoder {
            fast_path: false,
            ..encoder
        }
        .frames((1024, 768), &inputs)
        .unwrap();
        assert_eq!(slow.len(), 1);
        assert_eq!(
            ironrdp_pdu::find_size(&slow[0]).unwrap().unwrap().action,
            ironrdp_pdu::Action::X224
        );
    }

    #[test]
    fn rejects_outside_coordinates_and_excess_batches_before_encoding() {
        let pos = || Input::Move { x: 0, y: 0 };
        assert!(matches!(
            events((100, 100), &[pos(), Input::Move { x: 100, y: 0 }]),
            Err(Failure::Input)
        ));
        assert!(matches!(
            events(
                (100, 100),
                &[Input::Wheel {
                    horizontal: false,
                    delta: 0,
                    x: 1,
                    y: 100
                }]
            ),
            Err(Failure::Input)
        ));
        assert!(matches!(
            events((100, 100), &[pos(); 257]),
            Err(Failure::Input)
        ));
        let wheel = Input::Wheel {
            horizontal: false,
            delta: i16::MIN,
            x: 0,
            y: 0,
        };
        assert!(matches!(
            events((100, 100), &[wheel; 4]),
            Err(Failure::Input)
        ));
        let expanded = events((100, 100), &[wheel]).unwrap();
        assert_eq!(expanded.len(), 129);
        assert!(expanded[1..].iter().all(|e| matches!(e, FastPathInputEvent::MouseEvent(p) if p.number_of_wheel_rotation_units == -256)));
    }
}
