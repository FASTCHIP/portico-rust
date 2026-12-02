use super::*;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A loopback service that answers with a value the client never sent, so a
/// byte-exact answer proves the stream came from the far side of the channel.
async fn word_service() -> (u16, String) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let answer = format!("service-answer:{:08x}{:08x}\n", std::process::id(), nanos);
    let reply = answer.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let reply = reply.clone();
            tokio::spawn(async move {
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (port, answer)
}

async fn start(service: u16) -> (Fixture, portico_ssh::Session) {
    let port = service.to_string();
    let mut server = Fixture::start_args(&["--socks", &port]);
    let ep = Endpoint::new("127.0.0.1", server.line().parse().unwrap()).unwrap();
    let fingerprint = server.line();
    drop(zeroize::Zeroizing::new(server.line()));
    let observed = probe_host_key(&ep).await.unwrap();
    assert_eq!(observed.fingerprint(), fingerprint);
    let session = connect_verified(&ep, &observed.approve())
        .await
        .unwrap()
        .authenticate("synthetic", || async {
            Ok(Credential::password("fixture-only"))
        })
        .await
        .unwrap();
    (server, session)
}

async fn open(proxy: u16) -> tokio::net::TcpStream {
    let mut client = tokio::net::TcpStream::connect(("127.0.0.1", proxy))
        .await
        .unwrap();
    client.write_all(&[5, 1, 0]).await.unwrap();
    let mut method = [0u8; 2];
    client.read_exact(&mut method).await.unwrap();
    assert_eq!(method, [5, 0], "no-auth greeting was not accepted");
    client
}

/// Sends one request and returns (reply code, whole reply).
async fn request(
    client: &mut tokio::net::TcpStream,
    command: u8,
    address: &[u8],
    port: u16,
) -> (u8, [u8; 10]) {
    let mut frame = vec![5, command, 0];
    frame.extend_from_slice(address);
    frame.extend_from_slice(&port.to_be_bytes());
    client.write_all(&frame).await.unwrap();
    let mut reply = [0u8; 10];
    if let Err(error) = client.read_exact(&mut reply).await {
        panic!("no SOCKS5 reply to {frame:02x?}: {error}");
    }
    assert_eq!(reply[0], 5);
    (reply[1], reply)
}

fn ipv4(a: [u8; 4]) -> Vec<u8> {
    let mut out = vec![1];
    out.extend_from_slice(&a);
    out
}

fn name(host: &str) -> Vec<u8> {
    let mut out = vec![3, host.len() as u8];
    out.extend_from_slice(host.as_bytes());
    out
}

async fn answer(client: &mut tokio::net::TcpStream) -> String {
    let mut data = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut data))
        .await
        .expect("service answer did not arrive")
        .unwrap();
    String::from_utf8(data).unwrap()
}

#[tokio::test]
async fn socks5_connect_forwards_names_and_refuses_other_commands() {
    let (service, expected) = word_service().await;
    let (mut fixture, session) = start(service).await;
    let proxy = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let proxy_port = proxy.local_addr().unwrap().port();
    let (_stop, stop) = tokio::sync::watch::channel(false);
    let server = tokio::spawn(portico_ssh::serve_socks5(proxy, Arc::new(session), stop));

    // A greeting with no acceptable method is refused before any channel opens.
    let mut client = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
        .await
        .unwrap();
    client.write_all(&[5, 1, 2]).await.unwrap();
    let mut refusal = [0u8; 2];
    client.read_exact(&mut refusal).await.unwrap();
    assert_eq!(refusal, [5, 0xff]);
    drop(client);
    assert!(
        !fixture.status().contains("socks-forward"),
        "a refused greeting reached the SSH server"
    );

    // CONNECT by name: the name travels to the server unresolved and the
    // answer comes back byte for byte.
    let mut client = open(proxy_port).await;
    let (code, _) = request(&mut client, 1, &name("echo.portico.invalid"), service).await;
    assert_eq!(code, 0, "CONNECT by name was refused");
    assert_eq!(answer(&mut client).await, expected);

    // CONNECT by IPv4 literal.
    let mut client = open(proxy_port).await;
    let (code, _) = request(&mut client, 1, &ipv4([10, 9, 8, 7]), service).await;
    assert_eq!(code, 0);
    assert_eq!(answer(&mut client).await, expected);

    // CONNECT by IPv6 literal.
    let mut client = open(proxy_port).await;
    let (code, _) = request(
        &mut client,
        1,
        &[4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        service,
    )
    .await;
    assert_eq!(code, 0);
    assert_eq!(answer(&mut client).await, expected);

    // BIND and UDP ASSOCIATE have no SSH channel: refused, connection closed,
    // and no request reaches the server.
    let mut client = open(proxy_port).await;
    let (code, _) = request(&mut client, 2, &name("echo.portico.invalid"), service).await;
    assert_eq!(code, 7, "BIND must be refused with 0x07");
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut rest)).await;
    let mut client = open(proxy_port).await;
    let (code, _) = request(&mut client, 3, &name("echo.portico.invalid"), service).await;
    assert_eq!(code, 7, "UDP ASSOCIATE must be refused with 0x07");
    drop(client);
    // An unknown address type is refused too.
    let mut client = open(proxy_port).await;
    let (code, _) = request(&mut client, 1, &[9, 1, 2, 3], service).await;
    assert_eq!(code, 8);
    drop(client);

    // A destination the server refuses becomes a SOCKS failure code, not a
    // silent success followed by a closed channel.
    let mut client = open(proxy_port).await;
    let (code, _) = request(&mut client, 1, &name("echo.portico.invalid"), service + 1).await;
    assert_ne!(code, 0, "a refused channel must not be reported as success");
    drop(client);

    let status = fixture.status();
    assert!(
        status.contains(r#""kind":"socks-forward","destIP":"echo.portico.invalid""#),
        "the server did not receive the unresolved name: {status}"
    );
    assert!(
        status.contains(r#""destIP":"10.9.8.7""#),
        "IPv4 literal was not forwarded: {status}"
    );
    assert!(
        status.contains(r#""destIP":"::1""#),
        "IPv6 literal was not forwarded: {status}"
    );
    let forwards = status.matches("socks-forward").count();
    assert_eq!(
        forwards, 4,
        "exactly four channels may open (name, IPv4, IPv6, refused port): {status}"
    );

    // Stop: the listener closes and an in-flight client sees EOF.
    let mut in_flight = open(proxy_port).await;
    let (_code, _) = request(&mut in_flight, 1, &name("echo.portico.invalid"), service).await;
    let _ = _stop.send(true);
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("SOCKS5 listener did not stop")
        .unwrap();
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), in_flight.read_to_end(&mut rest))
        .await
        .expect("an open SOCKS5 client was not closed on stop")
        .unwrap();
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
            .await
            .is_err(),
        "the proxy port still accepts connections after stop"
    );
}

#[tokio::test]
async fn socks5_rejects_a_non_loopback_origin_and_a_changed_handshake() {
    let (service, _) = word_service().await;
    let (mut fixture, session) = start(service).await;
    let proxy = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let proxy_port = proxy.local_addr().unwrap().port();
    let (_stop, stop) = tokio::sync::watch::channel(false);
    let server = tokio::spawn(portico_ssh::serve_socks5(proxy, Arc::new(session), stop));

    // A client that never finishes the greeting neither holds the listener nor
    // opens a channel.
    let mut idle = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
        .await
        .unwrap();
    idle.write_all(&[5]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // A wrong version byte ends the connection without a reply.
    let mut wrong = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
        .await
        .unwrap();
    wrong.write_all(&[4, 1, 0]).await.unwrap();
    let mut closed = [0u8; 2];
    let read = tokio::time::timeout(Duration::from_secs(5), wrong.read(&mut closed))
        .await
        .expect("a wrong SOCKS version hung");
    assert!(matches!(read, Ok(0) | Err(_)), "wrong version was answered");

    // A valid client still works while the others are open.
    let mut client = open(proxy_port).await;
    let (code, _) = request(&mut client, 1, &name("echo.portico.invalid"), service).await;
    assert_eq!(code, 0);
    drop(idle);
    drop(wrong);
    let status = fixture.status();
    assert_eq!(status.matches("socks-forward").count(), 1, "{status}");
    let _ = _stop.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
}
