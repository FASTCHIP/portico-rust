# portico-ssh

Async SSH transport for the Portico desktop UI. The library does not start Node, invoke the system SSH client, use a system agent, execute individual remote commands, or discover hosts. A caller supplies the user-selected endpoint and credentials and owns all user interaction.

## Connection flow

1. `Endpoint::new(host, port)` uses the **exact** supplied host text and port as the pin identity. Persist that pair with `HostPin::key()` (an OpenSSH public key, not only the fingerprint).
2. For an unknown endpoint, `probe_host_key(&endpoint)` rejects the handshake and returns a `HostProbe` with the observed SHA-256 fingerprint and public key. Show the fingerprint and ask the user to verify it. Only after explicit approval call `HostProbe::approve()` and store the pin. For an existing endpoint, reconstruct `HostPin::new(endpoint, public_key)` from storage; never replace it automatically.
3. `connect_verified(&endpoint, &pin)` opens a fresh connection. `WrongPinEndpoint` and `HostKeyMismatch` are terminal for this attempt; do not retry unpinned or use the mismatch fingerprint as an implicit replacement.
4. After verification, `verified.authenticate(username, || async { ... })` invokes the credential source. Return `Credential::password(...)`, `Credential::PrivateKey(...)`, or `Credential::KeyFile { path, passphrase }`. A failed method never falls back to another one. The caller implements cancellation of its own prompt by dropping the future or returning `Error::Cancelled`.
5. The returned `Session` can open one `Pty` and one `TransferSession` concurrently on the same authenticated SSH connection. `Pty` exposes `write`, `read`, `resize`, and `close`. Use `tokio::select!` against UI input and `Pty::read()`, then perform a write or resize in the selected input branch. `PtyEvent` returns bytes; the UI carries incomplete UTF-8/VT sequences between events. End the loop on `PtyEvent::Closed`.

## File transfers

`read_dir` returns the canonical path and UTF-8 entries with optional size, mode, and time. `upload(local_file, remote_dir, basename)` and `download(remote_file, local_dir, basename)` publish a new file without overwriting an existing entry. Upload writes only to an exclusively created private stage, then uses SFTP v3 no-replace `RENAME` (requires a conforming server). Download publishes the private local stage using no-clobber persistence; it fails if the filesystem cannot provide no-clobber publication. Neither operation offers replacement or chooses a different name silently.

Interrupted downloads keep up to 16 private partials in the current SFTP session. Each retry compares every existing byte with the remote source, then appends the remaining bytes using that same remote handle. This can reread the entire prefix over the network. A different session or a restarted client begins with a fresh private file, never by adopting or cleaning up a matching filename. The server path and attributes are rechecked before no-clobber publication; this does not guarantee a snapshot of a file undergoing concurrent remote writes.

File size and directory entry caps default to 1 GiB and 10,000 respectively; configurable via `TransferLimits`, with hard ceilings of 1 TiB and 100,000. The client handles one SFTP operation at a time, reads in 32 KiB chunks, and caps an incoming SFTP packet at 256 KiB. Transfer steps have timeouts. Cancel a transfer by dropping its future; the worker finishes the outstanding request and tries to clean up its stage before serving the next operation. Close SFTP before disconnecting SSH if cleanup must complete. `PublishUnconfirmed` means the remote rename may already have completed; rediscover the destination rather than retrying automatically. `Cleanup` means remote cleanup could not be confirmed, for example after transport loss. The library does not delete the destination during cleanup.

Not part of this crate: host trust persistence/UI, keyboard-interactive and MFA, jump hosts, host certificates, SSH agent forwarding, terminal emulation, and remote editor/atomic overwrite. Password and selected Ed25519 keys are covered on the independent test fixture; RSA and encrypted key passphrase interoperability are not covered by that fixture.

## QA

`tests/fixture.cjs` is test-only. It starts an independent npm `ssh2` server on `127.0.0.1:0`, uses fresh synthetic Ed25519 keys, and implements an in-memory SFTP service. It attaches a synthetic child to a real OS PTY (`node-pty`, Windows ConPTY in the lab). The child echoes typed text and measures its TTY size before and after the SSH window change. It does not start a system shell. The default Node and npm module paths match the Windows lab; outside the private Cargo runner, set `PORTICO_QA_NODE`, `PORTICO_QA_SSH2`, or `PORTICO_QA_NODE_PTY` to override them. `cargo test -p portico-ssh` runs the fixture, not a mock client.
