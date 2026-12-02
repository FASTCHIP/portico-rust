use super::*;
use egui::{Color32, Context, Event, FullOutput, Pos2, RawInput, Rect, Shape};

fn contrast(a: Color32, b: Color32) -> f64 {
    fn luminance(c: Color32) -> f64 {
        [c.r(), c.g(), c.b()]
            .into_iter()
            .zip([0.2126, 0.7152, 0.0722])
            .map(|(n, k)| {
                let v = f64::from(n) / 255.0;
                k * if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            })
            .sum()
    }
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn black_green_control_edges_and_text_have_contrast() {
    let p = Theme::BlackGreen.palette();
    let v = visual(Theme::BlackGreen, p).visuals;
    for w in [
        v.widgets.inactive,
        v.widgets.hovered,
        v.widgets.active,
        v.widgets.open,
    ] {
        assert!(contrast(w.bg_stroke.color, w.weak_bg_fill) >= 3.0);
        assert!(contrast(rgb(p.text), w.weak_bg_fill) >= 4.5);
    }
    assert!(
        contrast(
            v.widgets.hovered.bg_stroke.color,
            v.widgets.inactive.bg_stroke.color
        ) >= 3.0
    );
    assert!(v.widgets.active.bg_stroke.width > v.widgets.hovered.bg_stroke.width);
}

#[test]
fn black_green_tabs_paint_selection_independently_of_pointer_and_focus() {
    let ctx = Context::default();
    let p = Theme::BlackGreen.palette();
    let frame = |events: Vec<Event>, focus: bool| {
        let mut rects = [Rect::NOTHING; 3];
        let out = ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(480., 100.))),
                ..Default::default()
            },
            |ui| {
                ui.set_style(visual(Theme::BlackGreen, p));
                ui.horizontal(|ui| {
                    let home = tab_button(ui, "Home", true, Theme::BlackGreen);
                    rects[0] = home.rect;
                    if focus {
                        home.request_focus();
                    }
                    rects[1] = tab_button(ui, "SSH", false, Theme::BlackGreen).rect;
                    rects[2] = ui.button("Settings").rect;
                });
            },
        );
        (out, rects)
    };
    let (_, r) = frame(vec![], false);
    let marker = |out: &FullOutput, tab: Rect| {
        out.shapes.iter().any(|s| matches!(&s.shape,Shape::LineSegment{points,stroke} if points.iter().all(|pt|tab.contains(*pt)) && stroke.width>=2.0 && stroke.color==rgb(p.accent)))
    };
    let has_edge = |out: &FullOutput, rect: Rect, stroke: Stroke| {
        out.shapes.iter().any(|s|matches!(&s.shape,Shape::Rect(a) if a.rect.contains(rect.center()) && a.rect.width()<rect.width()+10. && a.stroke==stroke))
    };
    let widgets = visual(Theme::BlackGreen, p).visuals.widgets;
    let (rest, _) = frame(vec![], false);
    assert!(marker(&rest, r[0]) && !marker(&rest, r[1]));
    assert!(has_edge(&rest, r[1], widgets.inactive.bg_stroke));
    for rect in [r[1], r[2]] {
        let pos = rect.center();
        let (hover, _) = frame(vec![Event::PointerMoved(pos)], false);
        assert!(marker(&hover, r[0]) && !marker(&hover, r[1]));
        assert!(has_edge(&hover, rect, widgets.hovered.bg_stroke));
        let button = |pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let (down, _) = frame(vec![button(true)], false);
        assert!(has_edge(&down, rect, widgets.active.bg_stroke));
        frame(vec![button(false), Event::PointerGone], false);
    }
    frame(vec![], true);
    let tab = |pressed| Event::Key {
        key: Key::Tab,
        physical_key: Some(Key::Tab),
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    frame(vec![tab(true), tab(false)], false);
    let (focus, _) = frame(vec![], false);
    assert!(has_edge(&focus, r[1], widgets.active.bg_stroke));
    assert!(marker(&focus, r[0]) && !marker(&focus, r[1]));
}
