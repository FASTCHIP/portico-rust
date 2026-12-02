use portico_terminal::{
    TerminalSize,
    telnet::{TelnetEvent, TelnetSession},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::{Duration, timeout},
};
#[tokio::test]
async fn credentials_are_not_sent_on_prompt_and_manual_io_is_duplex() {
    let ls = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = ls.local_addr().unwrap().port();
    let (signal, ready) = tokio::sync::oneshot::channel();
    let peer = tokio::spawn(async move {
        let (mut socket, addr) = ls.accept().await.unwrap();
        assert!(addr.ip().is_loopback());
        let mut offers = [0; 9];
        socket.read_exact(&mut offers).await.unwrap();
        assert_eq!(offers, [255, 251, 24, 255, 251, 31, 255, 253, 3]);
        socket
            .write_all(&[255, 253, 24, 255, 253, 31, 255, 250, 24, 1, 255, 240])
            .await
            .unwrap();
        let mut controls = [0u8; 29];
        socket.read_exact(&mut controls).await.unwrap();
        assert_eq!(&controls[..9], &[255, 250, 31, 0, 80, 0, 24, 255, 240]);
        assert_eq!(&controls[9..], b"\xff\xfa\x18\x00xterm-256color\xff\xf0");
        socket.write_all(b"lo").await.unwrap();
        socket.write_all(b"gin: Password: ").await.unwrap();
        let mut b = [0];
        assert!(
            timeout(Duration::from_millis(150), socket.read(&mut b))
                .await
                .is_err(),
            "client must not automatically send credentials"
        );
        signal.send(()).unwrap();
        let mut manual = [0; 8];
        socket.read_exact(&mut manual).await.unwrap();
        assert_eq!(&manual, b"sample\r\n");
        let mut resized = [0; 10];
        socket.read_exact(&mut resized).await.unwrap();
        assert_eq!(resized, [255, 250, 31, 0, 255, 255, 0, 31, 255, 240]);
        socket.write_all(&[79, 75, 255, 255]).await.unwrap();
        socket.shutdown().await.unwrap();
    });
    let mut sess = TelnetSession::connect("127.0.0.1", port, TerminalSize::new(80, 24).unwrap())
        .await
        .unwrap();
    timeout(Duration::from_secs(3), ready)
        .await
        .unwrap()
        .unwrap();
    sess.input(b"sample\r".to_vec()).await.unwrap();
    sess.resize(TerminalSize::new(255, 31).unwrap())
        .await
        .unwrap();
    let mut got = Vec::new();
    loop {
        match timeout(Duration::from_secs(3), sess.recv()).await.unwrap() {
            Some(TelnetEvent::Data(d)) => got.extend(d),
            Some(TelnetEvent::Closed) => break,
            x => panic!("unexpected Telnet event: {x:?}"),
        }
    }
    assert!(got.ends_with(b"OK\xff"));
    peer.await.unwrap();
    sess.close().await;
}
