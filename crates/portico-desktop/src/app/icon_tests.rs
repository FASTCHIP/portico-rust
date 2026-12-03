use super::tests::{click_at, fixture, frame, label};
use super::*;
use egui::{FullOutput, Pos2};
use portico_model::SessionIcon;

fn option(pic: &FullOutput, name: &str) -> Pos2 {
    let nodes = &pic.platform_output.accesskit_update.as_ref().unwrap().nodes;
    let b = nodes
        .iter()
        .find(|(_, n)| n.label() == Some(name) && n.supports_action(egui::accesskit::Action::Click))
        .unwrap_or_else(|| panic!("missing icon: {name}"))
        .1
        .bounds()
        .unwrap();
    egui::pos2(((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32)
}
#[test]
fn session_icon_picker_exposes_all_icons_selects_and_saves_from_profile_form() {
    let (mut app, _tx, rx) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut app, &ctx, 0., vec![]);
    let target = app.ws.snapshot.profiles[0].clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(
        Some(target),
        String::new(),
    )));
    frame(&mut app, &ctx, 0.1, vec![]);
    let form = frame(&mut app, &ctx, 0.2, vec![]);
    click_at(&mut app, &ctx, 0.3, label(&form, "По протоколу"));
    frame(&mut app, &ctx, 0.4, vec![]);
    let menu = frame(&mut app, &ctx, 0.5, vec![]);
    for icon in SessionIcon::ALL {
        option(&menu, icon.name(Language::Ru));
    }
    click_at(&mut app, &ctx, 0.6, option(&menu, "Маршрутизатор"));
    let chosen = frame(&mut app, &ctx, 0.7, vec![]);
    label(&chosen, "Маршрутизатор");
    click_at(&mut app, &ctx, 0.8, label(&chosen, "Сохранить"));
    assert!(
        matches!(rx.try_recv(),Ok(Command::SaveProfile{draft,..}) if draft.icon==Some(SessionIcon::Router))
    );
}
#[test]
fn session_icons_render_correct_atlas_tile_for_protocol_and_override() {
    let (mut app, _tx, _rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    for (i, (protocol, icon, expected)) in [
        (Protocol::Ssh, None, 0),
        (Protocol::Rdp, None, 1),
        (Protocol::Telnet, None, 2),
        (Protocol::Ssh, Some(SessionIcon::Globe), 7),
    ]
    .into_iter()
    .enumerate()
    {
        app.ws.snapshot.profiles[0].protocol = protocol;
        app.ws.snapshot.profiles[0].icon = icon;
        let scene = frame(&mut app, &ctx, 0.1 + i as f64, vec![]);
        let expected = egui::pos2((expected % 6) as f32 / 6., (expected / 6) as f32 / 4.);
        let row = label(&scene, "QA target");
        assert!(scene.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Rect(r) if r.brush.as_ref().is_some_and(|b|b.uv.min==expected) && r.rect.right()<row.x && (r.rect.center().y-row.y).abs()<2.)),"tree did not paint icon next to name: {protocol:?} {icon:?}");
    }
}
