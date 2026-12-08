use super::tests::{click_at, fixture, frame, has_text, label};
use super::*;
use egui::accesskit::{Action, ActionData, ActionRequest, NodeId, Role, TreeId};

fn set_text(id: NodeId, value: &str) -> egui::Event {
    egui::Event::AccessKitActionRequest(ActionRequest {
        action: Action::SetValue,
        target_tree: TreeId::ROOT,
        target_node: id,
        data: Some(ActionData::Value(value.into())),
    })
}

#[test]
fn accessible_session_filter_updates_visible_rows_without_selecting_or_connecting() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.snapshot.folders = vec!["Office/Архив".into(), "Off/Other".into()];
    let tree = frame(&mut app, &ctx, 0.1, vec![]);
    let nodes = &tree
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes;
    let (id, field) = nodes
        .iter()
        .find(|(_, n)| n.role() == Role::TextInput)
        .unwrap();
    let filtered = frame(&mut app, &ctx, 0.2, vec![set_text(*id, "АрХиВ")]);
    assert_eq!(app.query, "АрХиВ");
    assert_eq!(field.label(), Some("Фильтр сессий"));
    assert!(field.supports_action(Action::SetValue));
    assert!(has_text(&filtered, "▱ Архив") && !has_text(&filtered, "▱ Other"));
    frame(
        &mut app,
        &ctx,
        0.3,
        vec![
            set_text(*id, "two\nlines"),
            set_text(*id, &"x".repeat(32_768)),
        ],
    );
    assert_eq!(app.query, "АрХиВ");
    app.dialog = Some(Dialog::About);
    frame(&mut app, &ctx, 0.4, vec![set_text(*id, "blocked")]);
    assert_eq!(app.query, "АрХиВ");
    app.dialog = None;
    let cleared = frame(&mut app, &ctx, 0.5, vec![set_text(*id, "")]);
    assert!(app.query.is_empty() && has_text(&cleared, "▱ Other"));
    assert!(app.ws.selected.is_none() && commands.try_recv().is_err());
}

#[test]
fn accessible_sftp_address_is_not_a_navigation_command() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.snapshot.settings.language = Language::En;
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    frame(&mut app, &ctx, 0.1, vec![]);
    let request = commands
        .try_iter()
        .find_map(|c| match c {
            Command::ListDir { request, .. } => Some(request),
            _ => None,
        })
        .unwrap();
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/".into(),
        entries: vec![],
    });
    let listing = frame(&mut app, &ctx, 0.2, vec![]);
    let nodes = &listing
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes;
    let (id, _) = nodes
        .iter()
        .find(|(_, n)| n.role() == Role::TextInput && n.label() == Some("SFTP directory path"))
        .expect("accessible SFTP directory path");
    let painted = frame(&mut app, &ctx, 0.3, vec![set_text(*id, "/new")]);
    let remote = &app.ws.tab(pane).unwrap().sftp;
    assert_eq!(
        (remote.address.as_str(), remote.path.as_str()),
        ("/new", "/")
    );
    assert!(remote.pending.is_none());
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::ListDir { .. }))
    );
    click_at(&mut app, &ctx, 0.4, label(&painted, "↻"));
    assert!(
        commands
            .try_iter()
            .any(|c| matches!(c,Command::ListDir{pane: p,path,..} if p==pane && path=="/new"))
    );
}
