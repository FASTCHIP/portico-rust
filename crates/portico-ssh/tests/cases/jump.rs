use super::*;
use portico_ssh::{JumpRoute, Session};
use tokio::sync::oneshot;

async fn login(endpoint: &Endpoint, pin: &HostPin) -> Session {
    connect_verified(endpoint, pin)
        .await
        .unwrap()
        .authenticate("jump-user", || async {
            Ok(Credential::password("local-jump-only"))
        })
        .await
        .unwrap()
}
async fn wait_closed(peer: &mut Fixture, connection: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        let marker = format!(r#"{{"connection":{connection},"kind":"jump-close"}}"#);
        while !peer.status().contains(&marker) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn two_gateways_own_both_links_and_refuse_a_third() {
    let mut target = Fixture::start();
    let port = target.line();
    let target_fp = target.line();
    drop(zeroize::Zeroizing::new(target.line()));
    let mut b = Fixture::start_args(&["--jump-only", &port]);
    let middle = b.line();
    let middle_fp = b.line();
    drop(zeroize::Zeroizing::new(b.line()));
    let mut a = Fixture::start_args(&["--jump-only", &middle]);
    let ingress = Endpoint::new("127.0.0.1", a.line().parse().unwrap()).unwrap();
    let first_fp = a.line();
    drop(zeroize::Zeroizing::new(a.line()));
    let first = probe_host_key(&ingress).await.unwrap();
    assert_eq!(first.fingerprint(), first_fp);
    let second = Endpoint::new("target.portico.invalid", middle.parse().unwrap()).unwrap();
    let dest = Endpoint::new("target.portico.invalid", port.parse().unwrap()).unwrap();
    let (_keep, mut rx) = oneshot::channel();
    let route = JumpRoute::new(login(&ingress, &first.approve()).await, second).unwrap();
    let (route, key) = route.probe(&mut rx).await.unwrap();
    assert_eq!(key.fingerprint(), middle_fp);
    let inner = route
        .connect(&key.approve(), &mut rx)
        .await
        .unwrap()
        .authenticate("jump-user", || async {
            Ok(Credential::password("local-jump-only"))
        })
        .await
        .unwrap();
    assert!(target.status().contains(r#""connections":0"#));
    let route = JumpRoute::new(inner, dest).unwrap();
    let (route, key) = route.probe(&mut rx).await.unwrap();
    assert_eq!(key.fingerprint(), target_fp);
    let session = route
        .connect(&key.approve(), &mut rx)
        .await
        .unwrap()
        .authenticate("synthetic", || async {
            Ok(Credential::password("fixture-only"))
        })
        .await
        .unwrap();
    let mut files = session.open_sftp(TransferLimits::default()).await.unwrap();
    assert_eq!(
        files.read_dir("/nested").await.unwrap().entries[0].name,
        "seed.bin"
    );
    files.close().await.unwrap();
    assert!(matches!(
        JumpRoute::new(session, ingress),
        Err(Error::Limit(_))
    ));
    for peer in [&mut b, &mut a] {
        wait_closed(peer, 2).await;
        let history = peer.status();
        assert_eq!(history.matches("forward-request").count(), 2);
        assert!(!history.contains("unexpected-session"));
    }
}

#[tokio::test]
async fn one_gateway_separate_pins_cancellation_and_target_channels() {
    let mut target = Fixture::start();
    let port: u16 = target.line().parse().unwrap();
    let target_fp = target.line();
    let synthetic_key = zeroize::Zeroizing::new(target.line().replace("\\n", "\n"));
    let dest = Endpoint::new("target.portico.invalid", port).unwrap();
    let mut gw = Fixture::start_args(&["--jump-only", &port.to_string()]);
    let ingress = Endpoint::new("127.0.0.1", gw.line().parse().unwrap()).unwrap();
    let gw_fp = gw.line();
    drop(zeroize::Zeroizing::new(gw.line()));
    let probe = probe_host_key(&ingress).await.unwrap();
    assert_eq!(probe.fingerprint(), gw_fp);
    assert_ne!(gw_fp, target_fp);
    let gw_pin = probe.approve();
    let wrong = russh::keys::decode_secret_key(&synthetic_key, None).unwrap();
    let bad_gateway = HostPin::new(ingress.clone(), wrong.public_key().clone());
    let bad = connect_verified(&ingress, &bad_gateway).await;
    assert!(matches!(bad, Err(Error::HostKeyMismatch { .. })));
    assert!(gw.status().contains(r#""auth":[]"#));
    let route = JumpRoute::new(login(&ingress, &gw_pin).await, dest.clone()).unwrap();
    let (cancel, mut rx) = oneshot::channel();
    cancel.send(()).unwrap();
    assert!(matches!(route.probe(&mut rx).await, Err(Error::Cancelled)));
    wait_closed(&mut gw, 3).await;
    assert!(!gw.status().contains("forward-request"));
    assert!(target.status().contains(r#""connections":0,"auth":[]"#));
    let (_keep, mut rx) = oneshot::channel();
    let route = JumpRoute::new(login(&ingress, &gw_pin).await, dest.clone()).unwrap();
    assert!(matches!(
        route.connect(&gw_pin, &mut rx).await,
        Err(Error::WrongPinEndpoint { .. })
    ));
    wait_closed(&mut gw, 4).await;
    assert!(!gw.status().contains("forward-request"));
    let route = JumpRoute::new(login(&ingress, &gw_pin).await, dest.clone()).unwrap();
    let bad_target = HostPin::new(dest.clone(), gw_pin.key().clone());
    let calls = AtomicUsize::new(0);
    let attempt = async {
        route
            .connect(&bad_target, &mut rx)
            .await?
            .authenticate("synthetic", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Credential::password("fixture-only"))
            })
            .await
    }
    .await;
    assert!(matches!(attempt,Err(Error::HostKeyMismatch{actual,..}) if actual==target_fp));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(target.status().contains(r#""connections":1,"auth":[]"#));
    wait_closed(&mut gw, 5).await;
    let route = JumpRoute::new(login(&ingress, &gw_pin).await, dest.clone()).unwrap();
    let (route, probe) = route.probe(&mut rx).await.unwrap();
    assert_eq!(probe.endpoint(), &dest);
    assert_eq!(probe.fingerprint(), target_fp);
    assert!(target.status().contains(r#""connections":2,"auth":[]"#));
    let s = route
        .connect(&probe.approve(), &mut rx)
        .await
        .unwrap()
        .authenticate("synthetic", || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Credential::password("fixture-only"))
        })
        .await
        .unwrap();
    let mut pty = s
        .open_pty("xterm", TerminalSize::cells(80, 24))
        .await
        .unwrap();
    expect_output(&mut pty, b"fixture-pty-ready").await;
    pty.write(b"jump-proof\r").await.unwrap();
    expect_output(&mut pty, b"fixture-echo:jump-proof").await;
    let mut files = s.open_sftp(TransferLimits::default()).await.unwrap();
    assert_eq!(
        files.read_dir("/nested").await.unwrap().entries[0].name,
        "seed.bin"
    );
    files.close().await.unwrap();
    pty.close().await.unwrap();
    s.close().await.unwrap();
    wait_closed(&mut gw, 6).await;
    let status = target.status();
    assert!(status.contains(r#""auth":[{"connection":3,"method":"password"}]"#));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let events = gw.status();
    assert_eq!(events.matches("forward-request").count(), 3);
    assert!(!events.contains("unexpected-session"));
    // The target socket IS locally reachable. Denial by the gateway must not
    // trigger a direct connection, even when a direct connection would work.
    let direct = Endpoint::new("127.0.0.1", port).unwrap();
    let denied = JumpRoute::new(login(&ingress, &gw_pin).await, direct).unwrap();
    assert!(matches!(denied.probe(&mut rx).await, Err(Error::Ssh(_))));
    wait_closed(&mut gw, 7).await;
    assert!(target.status().contains(r#""connections":3"#));
    let pending = JumpRoute::new(
        login(&ingress, &gw_pin).await,
        Endpoint::new("pending.portico.invalid", port).unwrap(),
    )
    .unwrap();
    let (tx, mut stop) = oneshot::channel();
    let f = tokio::spawn(async move { pending.probe(&mut stop).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !gw
            .status()
            .contains(r#"{"connection":8,"kind":"forward-request"}"#)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tx.send(()).unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(3), f)
            .await
            .unwrap()
            .unwrap(),
        Err(Error::Cancelled)
    ));
    wait_closed(&mut gw, 8).await;
    assert!(target.status().contains(r#""connections":3"#));
}
