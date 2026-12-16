use super::*;
use ring::signature::Ed25519KeyPair;
use russh::keys::agent::client::AgentClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

fn string(bytes: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(bytes.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(bytes);
    out
}

// A fresh ssh2 user key lives only on the mock side of the duplex stream.
async fn mock(
    mut pipe: DuplexStream,
    key: russh::keys::PrivateKey,
    refuse: bool,
    count: u32,
) -> Vec<u8> {
    let public = key.public_key().to_bytes().unwrap();
    let seed = zeroize::Zeroizing::new(key.key_data().ed25519().unwrap().private.to_bytes());
    let signer = Ed25519KeyPair::from_seed_unchecked(seed.as_ref()).unwrap();
    let mut seen = Vec::new();
    while let Ok(n) = pipe.read_u32().await {
        assert!((1..=8192).contains(&n));
        let mut frame = vec![0; n as usize];
        pipe.read_exact(&mut frame).await.unwrap();
        seen.push(frame[0]);
        let response = match frame[0] {
            11 => {
                assert_eq!(frame, [11]);
                let mut out = vec![12];
                out.extend(count.to_be_bytes());
                for _ in 0..count {
                    out.extend(string(&public));
                    out.extend(string(b"disposable"));
                }
                out
            }
            13 => {
                let mut data = &frame[1..];
                assert_eq!(data.read_u32().await.unwrap() as usize, public.len());
                assert_eq!(&data[..public.len()], public);
                data = &data[public.len()..];
                let len = data.read_u32().await.unwrap() as usize;
                assert_eq!(&data[len..], &[0; 4]);
                if refuse {
                    vec![5]
                } else {
                    let mut signature = string(b"ssh-ed25519");
                    signature.extend(string(signer.sign(&data[..len]).as_ref()));
                    let mut out = vec![14];
                    out.extend(string(&signature));
                    out
                }
            }
            _ => panic!("unexpected agent operation"),
        };
        pipe.write_all(&string(&response)).await.unwrap();
    }
    seen
}

#[tokio::test]
async fn explicit_agent_pin_refusal_and_verified_pty() {
    let mut server = Fixture::start();
    let ep = Endpoint::new("127.0.0.1", server.line().parse().unwrap()).unwrap();
    let fingerprint = server.line();
    let encoded = zeroize::Zeroizing::new(server.line().replace("\\n", "\n"));
    let key = russh::keys::decode_secret_key(&encoded, None).unwrap();
    let observed = probe_host_key(&ep).await.unwrap();
    assert_eq!(observed.fingerprint(), fingerprint);
    let pin = observed.approve();
    let wrong = HostPin::new(ep.clone(), key.public_key().clone());
    for (step, count) in [1, 0, 2, 1, 1, 1].into_iter().enumerate() {
        let (client, pipe) = tokio::io::duplex(8192);
        let worker = tokio::spawn(mock(pipe, key.clone(), step == 4, count));
        let opens = AtomicUsize::new(0);
        let checks = AtomicUsize::new(0);
        let attempt = async {
            let verified = connect_verified(&ep, if step == 0 { &wrong } else { &pin }).await?;
            verified
                .authenticate_agent_with(
                    "synthetic",
                    || {
                        let check = checks.fetch_add(1, Ordering::SeqCst);
                        step != 3 || check < 2 // revoke trust just before signing
                    },
                    || {
                        opens.fetch_add(1, Ordering::SeqCst);
                        async move { Ok(AgentClient::connect(client)) }
                    },
                )
                .await
        }
        .await;
        assert_eq!(opens.load(Ordering::SeqCst), usize::from(step != 0));
        let seen = tokio::time::timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap();
        match step {
            0 => {
                assert!(matches!(attempt, Err(Error::HostKeyMismatch { .. })));
                assert_eq!(checks.load(Ordering::SeqCst), 0);
                assert!(server.status().contains(r#""connections":2,"auth":[]"#));
                assert!(seen.is_empty());
            }
            1 | 2 => {
                assert!(matches!(attempt, Err(Error::AgentIdentityRequired)));
                assert_eq!(seen, [11]);
            }
            3 => {
                assert!(attempt.is_err());
                assert_eq!(checks.load(Ordering::SeqCst), 3);
                assert_eq!(seen, [11]);
            }
            4 => {
                assert!(matches!(attempt, Err(Error::AgentUnavailable)));
                assert_eq!(seen, [11, 13]);
            }
            _ => {
                assert_eq!(seen, [11, 13]);
                let session = attempt.unwrap();
                let mut pty = session
                    .open_pty("xterm-256color", TerminalSize::cells(80, 24))
                    .await
                    .unwrap();
                expect_output(&mut pty, b"fixture-pty-ready").await;
            }
        }
        println!("step={step} agent requests={seen:?}");
    }
    let report = server.status();
    assert_eq!(report.matches(r#""signed":true"#).count(), 1);
    assert!(report.contains(r#"{"connection":7,"method":"publickey","signed":true}"#));
    assert!(!report.contains(r#""method":"password"#));
    assert!(!report.contains("keyboard-interactive"));
    println!("independent ssh2 verified exactly one signature, PTY ready, no fallback");
}
