//! The pinned-certificate window (plan items 7.1 and 8.1) as the user meets it:
//! masked rows, a two-step revoke, and no way to act on a list the store did
//! not describe.
use super::{
    tests::{click_text, fixture, frame, has_text},
    *,
};

const A: &str = "SHA256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const B: &str = "SHA256:ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

fn open(ctx: &egui::Context, app: &mut PtsrApp) {
    app.dialog = Some(Dialog::Trust(crate::forms::TrustForm::default()));
    frame(app, ctx, 0.01, vec![]);
}

#[test]
fn ssh_host_trust_opens_a_separate_masked_list() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    click_text(&mut app, &ctx, 0.3, "Отпечатки SSH…");
    assert!(has_text(
        &frame(&mut app, &ctx, 0.5, vec![]),
        "Чтение списка закреплений"
    ));
    assert!(matches!(commands.try_recv(), Ok(Command::ListSshPins)));
    let row = |digit: &str| ptsr_model::pins::Pin {
        host: "host.example".into(),
        port: 22,
        fingerprint: format!("SHA256:ABCDEFGH{}AAAA", digit.repeat(31)),
    };
    let reply = |key| Event::SshPins {
        rows: Some(vec![row(key)]),
        revoked: None,
    };
    app.ws.event(reply("a"));
    let picture = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(has_text(&picture, "SHA256:ABCDEFGH…AAAA"));
    assert!(!has_text(&picture, &row("a").fingerprint));
    click_text(&mut app, &ctx, 0.9, "Отозвать");
    assert!(has_text(
        &frame(&mut app, &ctx, 1., vec![]),
        "Подтвердить отзыв"
    ));
    // Same host, port and mask; the complete SSH key has changed.
    app.ws.event(reply("b"));
    assert!(!has_text(
        &frame(&mut app, &ctx, 1.1, vec![]),
        "Подтвердить отзыв"
    ));
    assert!(commands.try_recv().is_err());
    click_text(&mut app, &ctx, 1.4, "Отозвать");
    click_text(&mut app, &ctx, 1.7, "Подтвердить отзыв");
    assert!(matches!(commands.try_recv(), Ok(Command::ForgetSshPin(pin)) if pin == row("b")));
    assert!(commands.try_recv().is_err());
}

#[test]
fn pins_queue_busy_preserves_the_list_and_retry_waits_for_the_store() {
    use ptsr_model::command_queue::{self, Delivery};
    let (initial, _events, _commands) = fixture();
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(initial.ws.snapshot.clone()));
    let ctx = egui::Context::default();
    app.ws
        .event(Event::RdpPins(Some(format!("old.example\t3390\t{A}\n"))));
    let fill = |app: &mut PtsrApp| assert!(app.ws.send(Command::AddFolder("busy".into())));
    let drain = || {
        assert!(matches!(
            commands.recv(),
            Delivery::Command(Command::AddFolder(_))
        ))
    };
    fill(&mut app);
    frame(&mut app, &ctx, 0., vec![]);
    click_text(&mut app, &ctx, 0.3, "Сертификаты RDP…");
    assert!(app.dialog.is_none() && app.ws.notice.contains("Служба занята"));
    assert_eq!(app.ws.pins.rows()[0].host, "old.example");
    drain();
    click_text(&mut app, &ctx, 0.6, "Сертификаты RDP…");
    assert!(matches!(app.dialog, Some(Dialog::Trust(_))));
    assert!(!app.ws.pins.loaded());
    assert!(!app.ws.send(Command::AddFolder("probe".into())));
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::ListRdpPins)
    ));
    let picture = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&picture, "Чтение списка закреплений"));
    assert!(!has_text(&picture, "old.example:3390"));
    // Reopening during the same read cannot queue a second untagged result.
    app.dialog = None;
    frame(&mut app, &ctx, 0.8, vec![]);
    click_text(&mut app, &ctx, 1.1, "Сертификаты RDP…");
    assert!(matches!(app.dialog, Some(Dialog::Trust(_))));
    fill(&mut app);
    app.ws
        .event(Event::RdpPins(Some(format!("new.example\t3389\t{B}\n"))));
    assert!(has_text(
        &frame(&mut app, &ctx, 1.2, vec![]),
        "new.example:3389"
    ));
    app.ws.notice.clear();
    click_text(&mut app, &ctx, 1.5, "Отозвать");
    click_text(&mut app, &ctx, 1.8, "Подтвердить отзыв");
    assert!(app.ws.notice.contains("Служба занята"));
    assert!(has_text(
        &frame(&mut app, &ctx, 1.9, vec![]),
        "new.example:3389"
    ));
    drain();
    click_text(&mut app, &ctx, 2.2, "Отозвать");
    click_text(&mut app, &ctx, 2.5, "Подтвердить отзыв");
    assert!(!app.ws.pins.loaded());
    assert!(!app.ws.send(Command::AddFolder("probe".into())));
    assert!(
        matches!(commands.recv(), Delivery::Command(Command::ForgetRdpPin{host,port:3389,fingerprint}) if host=="new.example" && fingerprint==B)
    );
}

#[test]
fn pins_queue_refresh_and_read_again_keep_the_window_open() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    open(&ctx, &mut app);
    for (time, record, button) in [
        (0.4, None, "Прочитать заново"),
        (0.9, Some(format!("a.example\t3390\t{A}\n")), "Обновить"),
    ] {
        events.send(Event::RdpPins(record)).unwrap();
        frame(&mut app, &ctx, time - 0.2, vec![]);
        click_text(&mut app, &ctx, time, button);
        assert!(matches!(app.dialog, Some(Dialog::Trust(_))));
        assert_eq!(
            commands
                .try_iter()
                .filter(|c| matches!(c, Command::ListRdpPins))
                .count(),
            1
        );
        let shot = frame(&mut app, &ctx, time + 0.1, vec![]);
        assert!(has_text(&shot, "Чтение списка закреплений") && !has_text(&shot, "a.example:3390"));
    }
}

#[test]
fn the_window_reads_the_store_and_shows_only_masked_fingerprints() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    open(&ctx, &mut app);
    // Nothing has arrived yet: the window says so instead of showing "none".
    let pending = frame(&mut app, &ctx, 0.05, vec![]);
    assert!(has_text(&pending, "Чтение списка закреплений"));
    events
        .send(Event::RdpPins(Some(format!(
            "a.example\t3390\t{A}\nb.example\t3389\t{B}\n"
        ))))
        .unwrap();
    let picture = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&picture, "a.example:3390"));
    assert!(has_text(&picture, "b.example:3389"));
    assert!(has_text(&picture, "SHA256:00:11:22:33…ee:ff"));
    assert!(has_text(&picture, "SHA256:ff:ee:dd:cc…11:00"));
    // The middle of a fingerprint must not be on screen by default.
    assert!(!has_text(&picture, A));
    assert!(!has_text(&picture, B));
    assert!(
        commands
            .try_iter()
            .all(|c| !matches!(c, Command::ForgetRdpPin { .. }))
    );
}

#[test]
fn the_full_fingerprint_appears_only_when_the_person_asks() {
    let (mut app, events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    open(&ctx, &mut app);
    events
        .send(Event::RdpPins(Some(format!("a.example\t3390\t{A}\n"))))
        .unwrap();
    let picture = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(!has_text(&picture, A));
    click_text(&mut app, &ctx, 0.3, "Показать полный отпечаток");
    let picture = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&picture, A));
}

#[test]
fn a_revoke_needs_a_second_click_and_sends_the_row_that_was_shown() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    open(&ctx, &mut app);
    events
        .send(Event::RdpPins(Some(format!("a.example\t3390\t{A}\n"))))
        .unwrap();
    let _picture = frame(&mut app, &ctx, 0.1, vec![]);
    click_text(&mut app, &ctx, 0.3, "Отозвать");
    let armed = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&armed, "Подтвердить отзыв"));
    assert!(
        commands
            .try_iter()
            .all(|c| !matches!(c, Command::ForgetRdpPin { .. })),
        "one click must not revoke a certificate"
    );
    click_text(&mut app, &ctx, 0.6, "Подтвердить отзыв");
    let sent: Vec<Command> = commands.try_iter().collect();
    assert!(
        sent.iter().any(|c| matches!(
            c,
            Command::ForgetRdpPin { host, port, fingerprint }
                if host == "a.example" && *port == 3390 && fingerprint == A
        )),
        "second click sends the exact row, got {sent:?}"
    );
    // The window stays open so the refreshed record can be read.
    assert!(matches!(app.dialog, Some(Dialog::Trust(_))));
}

#[test]
fn a_refresh_that_loses_the_row_drops_the_confirmation_instead_of_moving_it() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    open(&ctx, &mut app);
    events
        .send(Event::RdpPins(Some(format!("a.example\t3390\t{A}\n"))))
        .unwrap();
    let _picture = frame(&mut app, &ctx, 0.1, vec![]);
    click_text(&mut app, &ctx, 0.3, "Отозвать");
    let armed = frame(&mut app, &ctx, 0.4, vec![]);
    // The confirmation has to be open before the refresh, otherwise the check
    // below would pass on a click that never arrived.
    assert!(has_text(&armed, "Подтвердить отзыв"));
    // The same address comes back with a different certificate: the confirmed
    // row no longer exists, so the confirmation must not carry over.
    events
        .send(Event::RdpPins(Some(format!(
            "a.example\t3390\t{B}\nb.example\t3389\t{A}\n"
        ))))
        .unwrap();
    let refreshed = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(!has_text(&refreshed, "Подтвердить отзыв"));
    assert!(has_text(&refreshed, "b.example:3389"));
    assert!(
        commands
            .try_iter()
            .all(|c| !matches!(c, Command::ForgetRdpPin { .. }))
    );
}

#[test]
fn pin_limit_hides_rows_and_offers_retry_without_claiming_corruption() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    open(&ctx, &mut app);
    let text = format!("row\t3389\t{A}\n").repeat(900);
    assert!(text.len() > ptsr_model::pins::MAX_RECORD);
    events.send(Event::RdpPins(Some(text))).unwrap();
    let shot = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&shot, "Список закреплений слишком велик"));
    assert!(!has_text(&shot, "повреждён") && !has_text(&shot, "Отозвать"));
    assert!(!has_text(&shot, "Закреплённых сертификатов нет"));
    assert!(app.ws.pins.rows().is_empty());
    events.send(Event::RdpPinsTooLarge).unwrap();
    let shot = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(has_text(&shot, "Список закреплений слишком велик"));
    click_text(&mut app, &ctx, 0.4, "Прочитать заново");
    assert_eq!(
        commands
            .try_iter()
            .filter(|c| matches!(c, Command::ListRdpPins))
            .count(),
        1
    );
    events.send(Event::RdpPins(Some(String::new()))).unwrap();
    let empty = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(has_text(&empty, "Закреплённых сертификатов нет"));
}

#[test]
fn an_unreadable_trust_file_is_not_an_empty_list() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    open(&ctx, &mut app);
    events.send(Event::RdpPins(None)).unwrap();
    let picture = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&picture, "Файл доверия не читается"));
    // An empty list says something different, and offers no buttons at all.
    assert!(!has_text(&picture, "Закреплённых сертификатов нет"));
    assert!(
        commands
            .try_iter()
            .all(|c| !matches!(c, Command::ForgetRdpPin { .. }))
    );
    events.send(Event::RdpPins(Some(String::new()))).unwrap();
    let empty = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&empty, "Закреплённых сертификатов нет"));
    assert!(!has_text(&empty, "Файл доверия не читается"));
}

#[test]
fn two_certificates_for_one_address_are_marked() {
    let (mut app, events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    open(&ctx, &mut app);
    events
        .send(Event::RdpPins(Some(format!(
            "a.example\t3390\t{A}\na.example\t3390\t{B}\n"
        ))))
        .unwrap();
    let picture = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&picture, "у адреса больше одного отпечатка"));
}
