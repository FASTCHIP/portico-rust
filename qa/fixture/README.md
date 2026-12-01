# Independent FreeRDP test peer

`wheel-peer.c` and `runtime-lock.win32-x64.json` are byte-for-byte Git blobs from the public **FASTCHIP/portico** tag `v0.1.0-19.ru.preview` (commit `ca126ee3da1b32e48e8b14905302d60cd2400933`). Original paths: `scripts/security-qa/wheel-peer.c` and `native/rdp/runtime-lock.win32-x64.json`. The fixture is MIT; it is not part of the Rust client. The lock lists separately licensed inputs for the test peer, not dependencies of the shipped client.

For the optional Windows interoperability test, prepare the matching MinGW SDK (headers, import libraries, OpenSSL) and the **complete** pinned `win32-x64` directory. The SDK used for compiling the peer and the DLL directory used for running it are separate inputs. No unpacked SDK or DLLs are tracked. Use a scratch directory you own; the harness removes its temporary key and server data after each run. No Windows account or trust-store change is required.

```powershell
cargo build --locked
python qa/windows-freerdp-smoke.py --client target/debug/portico-rdp.exe --sdk $sdk --gcc $gcc --runtime $runtime --work $scratch
```
