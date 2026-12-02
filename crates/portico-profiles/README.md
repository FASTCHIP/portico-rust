# Profiles startup and file interchange

## Rust API

```rust
use portico_profiles::{
    Store,
    adapter::{ExportFormat, ImportFormat, preview_import_file},
};

// The caller obtains both absolute paths from explicit user file selections.
let preview = preview_import_file(chosen_open_path, ImportFormat::PorticoJson)?;
// Display preview.rows() as plain text; the user selects zero-based row indices.
// The last parameter separately authorizes source folder declarations (including empty folders).
let added = store.apply_import_preview(&preview, selected_indices, false)?;
store.export_metadata_file(chosen_new_save_path, ExportFormat::PorticoJson)?;
```

- `preview_import_file` is read-only and has no default profile or registry lookup. It accepts a selected regular file, caps file reads at 16 MiB, rejects private-store filenames and final-component symlinks/reparse points, and returns only `name`, `folder`, `protocol`, `host`, `port`, and `username` per row. `source_folders()` and `skipped()` are separate from the rows. Preview data is inert; the caller must render metadata as text rather than markup or commands. There is no UI/IPC wiring in this crate.
- `apply_import_preview` uses the captured preview; it does not re-read the input. All indices must be valid before any store change. Duplicate selections and identical six-field records add at most one row, including across restart. Existing profiles, credentials and pins are not replaced. New rows get local IDs and no passwords. Empty selections without folder opt-in are no-ops.
- `export_metadata_file` supports `NativeJson` (`portico-rust-sessions-v1`, same DTO as the existing `Store::export_metadata`) and `PorticoJson` (`portico-sessions-v1`). The new file is installed atomically without overwriting existing files. The compatibility format emits synthetic IDs and the literal `cfg.auth: "password"` solely because the original reader requires them; no password or authentication options are exported.

## Compatibility boundaries

Source contract: local Git tag `v0.1.0-19.ru.preview`, commit `ca126ee3da1b32e48e8b14905302d60cd2400933`: `electron/profileIpc.ts` (bundle/bare-array routing), `electron/profiles.ts` (nested cfg and dedup tuple), `electron/mobaBookmarks.ts` (bookmark fields, mappings and encodings), `electron/putty.ts` (SSH-only session metadata and session-name decoding). The Electron files are unchanged.

- Portico: a UTF-8 bare session array or the `{format, folders, sessions}` bundle. Nested `cfg` contributes only `host`, `port` and `username`. Ports use JSON integers or decimal strings; unlike JavaScript number coercion exotic string spellings such as hex are rejected. The Rust host, folder, and control-character policies still apply. The private Electron database, accounts, jump hosts, macros, credentials, auth settings, keys and pins are not import formats/fields.
- MobaXterm: only `[Bookmarks]` and `[Bookmarks_N]` from a selected `.ini`/`.mxtsessions`. Supports UTF-8 (optional BOM), BOM-marked UTF-16LE and Windows-1251 fallback. A bookmark is `#icon#kind%host%port%user…`: `0`/`7` → SSH, `1` → Telnet, `4` → RDP. Invalid/unsupported bookmark rows are counted, not imported. `SubRep` gives logical folder metadata, and the total size of copied folder strings has a separate cap to prevent short files from creating huge previews. Password/credential/macro sections and suffix fields aren't interpreted.
- PuTTY: optional selected `.reg` file only (`Windows Registry Editor Version 5.00` or `REGEDIT4`, UTF-8 or BOM-marked UTF-16LE). Reads only session sections under the HKCU PuTTY Sessions key, SSH rows (`HostName`, optional `PortNumber` DWORD, `UserName`, `Protocol`); decodes PuTTY’s percent-encoded **session name** and `.reg` string escapes, not variables or commands. No registry calls, registration, non-SSH protocols, Windows ANSI decoding, or generalized registry parser. In particular host-key, key-file, password and proxy settings are ignored.

## Credential format and migration

Each saved password is a v2 envelope with two DPAPI `Scope::User` blobs: the password ciphertext (still bound to its destination) and a separate fixed-marker attestation. The attestation uses distinct DPAPI additional entropy covering a length-delimited identity binding and every byte of the password ciphertext. No standalone hash implementation or dependency is needed. Opening a store structurally validates both files and unprotects **only the marker**, not either class of password. `snapshot()` projects metadata from the in-memory state already validated by open/commit; it doesn't rerun DPAPI or inspect the disk. Transport still has to satisfy the existing exact-identity/pin/TLS contract before password use.

Unattested v1 **credential envelopes** are rejected, not migrated, stripped or overwritten. A v1 database containing no credentials remains readable because the outer database schema did not change. If an old store contains saved passwords, preserve it and use a trusted older build against that copy to export metadata, then import into a separate new store and re-enter credentials. This build has no password migration path. An inaccessible DPAPI attestation fails closed. Attestation authenticates existing envelopes against file corruption and destination substitution, not the whole datastore against deletion, rollback or a process already running as the same Windows user. It proves that the original password blob passed unprotect when sealed; a later OS failure affecting only that blob's master key may still surface at the explicit password access. Tests mutate serialized DPAPI key references, not the Windows key store or any working user profile.

## Verification

`artifacts/full-port/profiles-integration/gates.json` binds the real Windows wrapper run to the crate and dependency inputs and records native exit codes. `root-*.stdout.txt` / `root-*.stderr.txt` contain the actual three gates. Tests include a counter at the password DPAPI call (fresh child: 0 after open, 0 after snapshot/file export, 1 after proper transport access), fail-closed envelope/key-reference/identity mutations with byte-preserved files, independent fixed JSON export shape, source-style import fixtures, selected-row and dedup semantics, and bounds.
