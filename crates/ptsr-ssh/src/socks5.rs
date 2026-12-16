//! SOCKS5 (RFC 1928) over one authenticated SSH session.
//!
//! The local proxy is bound to loopback by its caller and only CONNECT is
//! supported: every request becomes a `direct-tcpip` channel on the session the
//! user already authenticated, so the server resolves the name. No local DNS,
//! no new login and no BIND/UDP relay.

use crate::{Error, Session};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const GREETING_TIMEOUT: Duration = Duration::from_secs(10);
const REPLY_OK: u8 = 0x00;
const REPLY_FAILURE: u8 = 0x01;
const REPLY_REFUSED: u8 = 0x05;
const REPLY_COMMAND: u8 = 0x07;
const REPLY_ADDRESS: u8 = 0x08;
const REPLY_NEEDS_AUTH: u8 = 0xff;

async fn read_exact(
    client: &mut TcpStream,
    buffer: &mut [u8],
    operation: &'static str,
) -> Result<(), Error> {
    tokio::time::timeout(GREETING_TIMEOUT, client.read_exact(buffer))
        .await
        .map_err(|_| Error::Timeout(operation))??;
    Ok(())
}

/// Success reply with an all-zero IPv4 bound address: the caller never needs
/// the local side of a forwarded channel.
async fn reply(client: &mut TcpStream, code: u8) -> Result<(), Error> {
    client.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    Ok(())
}

/// Serves one SOCKS5 client until it closes. Protocol errors end the client
/// without touching the session; a refused channel is reported, not swallowed.
pub async fn serve_client(
    mut client: TcpStream,
    session: &Session,
    origin: u16,
) -> Result<(), Error> {
    let result = exchange(&mut client, session, origin).await;
    // A refusal is answered before the unread tail of the request is consumed.
    // Closing with that tail pending turns the reply into a TCP reset on
    // Windows, so half-close and drain briefly first.
    let _ = client.shutdown().await;
    let mut sink = [0u8; 512];
    let _ = tokio::time::timeout(Duration::from_millis(250), async {
        loop {
            match client.read(&mut sink).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await;
    result
}

async fn exchange(client: &mut TcpStream, session: &Session, origin: u16) -> Result<(), Error> {
    let mut greeting = [0u8; 2];
    read_exact(client, &mut greeting, "SOCKS5 greeting").await?;
    if greeting[0] != 5 || greeting[1] == 0 {
        return Err(Error::SocksProtocol);
    }
    let mut methods = vec![0u8; usize::from(greeting[1])];
    read_exact(client, &mut methods, "SOCKS5 methods").await?;
    if !methods.contains(&0) {
        client.write_all(&[5, REPLY_NEEDS_AUTH]).await?;
        return Ok(());
    }
    client.write_all(&[5, 0]).await?;

    let mut request = [0u8; 4];
    read_exact(client, &mut request, "SOCKS5 request").await?;
    if request[0] != 5 || request[2] != 0 {
        return Err(Error::SocksProtocol);
    }
    let host = match request[3] {
        1 => {
            let mut address = [0u8; 4];
            read_exact(client, &mut address, "SOCKS5 IPv4 target").await?;
            std::net::Ipv4Addr::from(address).to_string()
        }
        3 => {
            let mut length = [0u8; 1];
            read_exact(client, &mut length, "SOCKS5 name length").await?;
            if length[0] == 0 {
                reply(client, REPLY_ADDRESS).await?;
                return Ok(());
            }
            let mut name = vec![0u8; usize::from(length[0])];
            read_exact(client, &mut name, "SOCKS5 name").await?;
            if name.contains(&0) {
                reply(client, REPLY_ADDRESS).await?;
                return Ok(());
            }
            let Ok(name) = String::from_utf8(name) else {
                reply(client, REPLY_ADDRESS).await?;
                return Ok(());
            };
            name
        }
        4 => {
            let mut address = [0u8; 16];
            read_exact(client, &mut address, "SOCKS5 IPv6 target").await?;
            std::net::Ipv6Addr::from(address).to_string()
        }
        _ => {
            reply(client, REPLY_ADDRESS).await?;
            return Ok(());
        }
    };
    let mut port = [0u8; 2];
    read_exact(client, &mut port, "SOCKS5 target port").await?;
    let port = u16::from_be_bytes(port);
    if request[1] != 1 {
        // BIND and UDP ASSOCIATE are not offered: an SSH channel cannot carry them.
        reply(client, REPLY_COMMAND).await?;
        return Ok(());
    }
    match session.direct_stream(&host, port, origin).await {
        Ok(mut remote) => {
            reply(client, REPLY_OK).await?;
            let _ = tokio::io::copy_bidirectional(client, &mut remote).await;
            Ok(())
        }
        Err(Error::Timeout(_)) => {
            reply(client, REPLY_FAILURE).await?;
            Err(Error::Timeout("dynamic forward"))
        }
        Err(Error::Cancelled) => Err(Error::Cancelled),
        Err(Error::InvalidTunnelTarget) => {
            reply(client, REPLY_ADDRESS).await?;
            Ok(())
        }
        Err(_) => {
            reply(client, REPLY_REFUSED).await?;
            Ok(())
        }
    }
}

/// Accepts SOCKS5 clients on a loopback listener until `stop` fires. Existing
/// connections are aborted on stop so the peer sees EOF immediately.
pub async fn serve_socks5(
    listener: tokio::net::TcpListener,
    session: Arc<Session>,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    let mut clients = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            accepted = listener.accept() => {
                let Ok((client, origin)) = accepted else { break };
                if !origin.ip().is_loopback() {
                    continue;
                }
                let session = Arc::clone(&session);
                clients.spawn(async move {
                    let _ = serve_client(client, &session, origin.port()).await;
                });
            }
            Some(_) = clients.join_next() => {}
        }
    }
    clients.abort_all();
    while clients.join_next().await.is_some() {}
}
