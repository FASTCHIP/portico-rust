use super::*;
use zeroize::Zeroizing;

async fn interactive_status_after_close(server: &mut Fixture, conn: usize) -> String {
    let closed = format!(r#"{{"connection":{conn},"kind":"interactive-closed"}}"#);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = server.status();
            if status.contains(&closed) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("own socket did not close")
}

#[tokio::test]
async fn empty_prompt_is_rejected_before_callback_and_sends_no_response() {
    let mut server = Fixture::start();
    let ep = Endpoint::new("127.0.0.1", server.line().parse().unwrap()).unwrap();
    let pin = probe_host_key(&ep).await.unwrap().approve();
    let mut calls = 0;
    let result = connect_verified(&ep, &pin)
        .await
        .unwrap()
        .authenticate_interactive("interactive-rfc-invalid", |_| {
            calls += 1;
            async { Ok(vec![Zeroizing::new(String::new())]) }
        })
        .await;
    let status = interactive_status_after_close(&mut server, 2).await;
    assert_eq!(calls, 0, "empty prompt reached the callback: {status}");
    assert!(matches!(result, Err(Error::Limit("interactive challenge"))));
    assert!(!status.contains("interactive-invalid-response"), "{status}");
    assert!(
        status.contains(r#""auth":[{"connection":2,"method":"keyboard-interactive"}]"#),
        "{status}"
    );
}

#[tokio::test]
async fn informational_round_and_empty_answer_have_distinct_wire_responses() {
    let mut server = Fixture::start();
    let ep = Endpoint::new("127.0.0.1", server.line().parse().unwrap()).unwrap();
    let pin = probe_host_key(&ep).await.unwrap().approve();
    let mut round = 0;
    connect_verified(&ep, &pin)
        .await
        .unwrap()
        .authenticate_interactive("interactive-rfc-valid", |request| {
            round += 1;
            let answers = match round {
                1 => {
                    assert_eq!(request.title, "QA");
                    assert_eq!(request.instructions, "Informational round");
                    assert!(request.fields.is_empty());
                    vec![]
                }
                2 => {
                    assert!(request.title.is_empty());
                    assert!(request.instructions.is_empty());
                    assert_eq!(request.fields.len(), 1);
                    assert_eq!(request.fields[0].label, "Optional value:");
                    assert!(request.fields[0].echo);
                    vec![Zeroizing::new(String::new())]
                }
                _ => panic!("unexpected round"),
            };
            async move { Ok(answers) }
        })
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    assert_eq!(round, 2);
    let status = interactive_status_after_close(&mut server, 2).await;
    for kind in [
        "interactive-zero-responses",
        "interactive-one-empty-response",
    ] {
        assert_eq!(
            status
                .matches(&format!(r#"{{"connection":2,"kind":"{kind}"}}"#))
                .count(),
            1,
            "{status}"
        );
    }
}

#[tokio::test]
async fn two_rounds_verified_no_fallback_and_cancel() {
    let mut server = Fixture::start();
    let ep = Endpoint::new("127.0.0.1", server.line().parse().unwrap()).unwrap();
    let server_key = server.line();
    let key = Zeroizing::new(server.line().replace("\\n", "\n"));
    let wrong = russh::keys::decode_secret_key(&key, None).unwrap();
    let pin = probe_host_key(&ep).await.unwrap().approve();
    assert_eq!(pin.fingerprint(), server_key);
    let wrong_pin = HostPin::new(ep.clone(), wrong.public_key().clone());
    let calls = AtomicUsize::new(0);
    let result = async {
        connect_verified(&ep, &wrong_pin)
            .await?
            .authenticate_interactive("interactive-fixture", |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Err(Error::Cancelled) }
            })
            .await
    }
    .await;
    assert!(matches!(result, Err(Error::HostKeyMismatch { .. })));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(server.status().contains(r#""auth":[]"#));
    for (mode, conn, expected_answers) in [
        ("ok", 3, 2),
        ("wrong", 4, 2),
        ("cancel", 5, 1),
        ("count", 6, 1),
    ] {
        let mut round = 0;
        let result = connect_verified(&ep, &pin)
            .await
            .unwrap()
            .authenticate_interactive("interactive-fixture", |request| {
                round += 1;
                assert_eq!(request.title, "QA");
                assert_eq!(request.instructions, "Local fixture only");
                assert_eq!(request.fields.len(), 1);
                assert!(!request.fields[0].echo);
                assert_eq!(
                    request.fields[0].label,
                    if round == 1 {
                        "First factor:"
                    } else {
                        "Second factor:"
                    }
                );
                let response = match (round, mode) {
                    (1, _) => Ok(vec![Zeroizing::new(String::from("dummy-first"))]),
                    (2, "ok") => Ok(vec![Zeroizing::new(String::from("dummy-second"))]),
                    (2, "wrong") => Ok(vec![Zeroizing::new(String::from("dummy-wrong"))]),
                    (2, "cancel") => Err(Error::Cancelled),
                    (2, "count") => Ok(Vec::new()),
                    _ => panic!("unexpected round"),
                };
                async move { response }
            })
            .await;
        assert_eq!(round, 2);
        match mode {
            "ok" => {
                let session = result.unwrap();
                let mut sftp = session.open_sftp(TransferLimits::default()).await.unwrap();
                assert!(
                    sftp.read_dir("/nested")
                        .await
                        .unwrap()
                        .entries
                        .iter()
                        .any(|e| e.name == "seed.bin")
                );
                sftp.close().await.unwrap();
                session.close().await.unwrap();
            }
            "wrong" => assert!(matches!(result, Err(Error::AuthenticationRejected))),
            "cancel" => assert!(matches!(result, Err(Error::Cancelled))),
            "count" => assert!(matches!(result, Err(Error::InvalidInteractiveReply))),
            _ => unreachable!(),
        }
        let event = |k: &str| format!("{{\"connection\":{conn},\"kind\":\"{k}\"}}");
        let status = interactive_status_after_close(&mut server, conn).await;
        assert_eq!(
            status.matches(&event("interactive-answer")).count(),
            expected_answers
        );
        assert_eq!(
            status.contains(&event("interactive-accepted")),
            mode == "ok"
        );
        assert_eq!(status.contains(&event("sftp")), mode == "ok");
        assert!(!status.contains(&event("shell")));
        assert_eq!(
            status
                .matches(&format!("{{\"connection\":{conn},\"method\":"))
                .count(),
            1
        );
        assert!(!status.contains("dummy-"));
    }
}
