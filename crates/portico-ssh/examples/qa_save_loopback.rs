//! QA only: fixed path, loopback and ephemeral peer pin, never a general SSH client.
use portico_ssh::{Credential, Endpoint, Error, SourceState, connect_verified, probe_host_key};
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut args = std::env::args().skip(1);
    let ep = Endpoint::new("127.0.0.1", args.next().unwrap().parse().unwrap()).unwrap();
    let expected = args.next().unwrap();
    let scenario = args.next().unwrap();
    assert!(args.next().is_none());
    let pin = probe_host_key(&ep).await.unwrap();
    assert_eq!(pin.fingerprint(), expected);
    let sess = connect_verified(&ep, &pin.approve())
        .await
        .unwrap()
        .authenticate("qa-save", || async {
            Ok(Credential::password("ephemeral-loopback-only"))
        })
        .await
        .unwrap();
    let mut channel = sess.open_sftp(Default::default()).await.unwrap();
    let mut original = channel.open_text("/edit.conf").await.unwrap();
    assert_eq!(original.text(), "alpha\r\n");
    let text = "\u{feff}тест\r\n".repeat(5000);
    let payload = match scenario.as_str() {
        "self-unreadable" => "x".repeat(256 * 1024 + 1),
        "control" => "x\0y".to_owned(),
        _ => text.clone(),
    };
    let r = channel.save_text(&mut original, &payload).await;
    match scenario.as_str() {
        "success" => {
            assert_eq!(r.unwrap(), text.len() as u64);
            assert_eq!(
                channel.check_text(&original).await.unwrap(),
                SourceState::Unchanged
            );
            assert_eq!(channel.open_text("/edit.conf").await.unwrap().text(), text);
        }
        "raced" => assert!(matches!(r, Err(Error::Conflict)), "{r:?}"),
        "removed" => assert!(matches!(r, Err(Error::MissingSource)), "{r:?}"),
        "unsupported" | "rejected" => assert!(matches!(r, Err(Error::ReplaceUnsupported)), "{r:?}"),
        "lost-ack" => assert!(matches!(r, Err(Error::PublishUnconfirmed(_))), "{r:?}"),
        "corrupt" => assert!(matches!(r, Err(Error::StageUnconfirmed)), "{r:?}"),
        "self-unreadable" => assert!(matches!(r, Err(Error::Limit(_))), "{r:?}"),
        "control" => assert!(matches!(r, Err(Error::NotText)), "{r:?}"),
        "deny-mode" | "deny-open" => assert!(matches!(r, Err(Error::Sftp(_))), "{r:?}"),
        _ => panic!("unknown scenario"),
    };
    if scenario != "success" {
        assert_eq!(original.text(), "alpha\r\n");
    }
    if scenario != "lost-ack" {
        channel.close().await.unwrap();
        sess.close().await.unwrap();
    }
    println!("PASS {scenario}");
}
