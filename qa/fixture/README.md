# Independent FreeRDP test peer

`wheel-peer.c` and `runtime-lock.win32-x64.json` are byte-for-byte Git blobs from the public **FASTCHIP/portico** tag `v0.1.0-19.ru.preview` (commit `ca126ee3da1b32e48e8b14905302d60cd2400933`). Original paths: `scripts/security-qa/wheel-peer.c` and `native/rdp/runtime-lock.win32-x64.json`. The fixture is MIT; it is not part of the Rust client. The lock lists separately licensed inputs for the test peer, not dependencies of the shipped client.

For the optional Windows interoperability test, prepare the matching MinGW SDK (headers, import libraries, OpenSSL) and the **complete** pinned `win32-x64` directory. The SDK used for compiling the peer and the DLL directory used for running it are separate inputs. No unpacked SDK or DLLs are tracked. Use a scratch directory you own; the harness removes its temporary key and server data after each run. No Windows account or trust-store change is required.

```powershell
cargo build --locked --release
python qa/windows-freerdp-smoke.py --client target/release/portico-rdp.exe --sdk $sdk --gcc $gcc --runtime $runtime --work $scratch
```

The client runs without the SDK or fixture runtime on its `PATH`. The harness generates two independent, short-lived, self-signed RSA server leaves (A and B), with `localhost` and `127.0.0.1` SANs, `serverAuth`, and `CA:false`. Each disposable client trust directory contains exactly one `server-cert.der`. After two unauthenticated X.224 negotiations, the harness checks these TLS outcomes on the same loopback port:

| Server leaf | Explicit trust | Expected client result |
| --- | --- | --- |
| A | A | exit 0, `RDP_TLS_VERIFIED`, `certificate=pinned`, `authenticated=false` |
| A (repeat) | A | same result on a fresh connection |
| B | A (unchanged) | exit 1, empty stdout, stderr starts with `RDP_TLS_REJECTED` |
| B | B (separate directory) | exit 0, `RDP_TLS_VERIFIED`, `certificate=pinned`, `authenticated=false` |

The rotation replaces the peer's own `server.crt` and `server.key` between connections, without a restart or port change; the fixture opens them on accept. The harness compares the synthetic home tree and file hashes after each attempt to detect a persisted change to either pin or additional files. Its JSON reports the six TCP accepts, zero `QA_LOGIN` callbacks and zero `QA_READY` events counted from the peer log, not inferred from client output. Those counters do **not** measure TLS application bytes. The harness stops the peer and removes the temporary keys and profiles, including on failure; it never includes private keys in the JSON.
