//! Offline Linux kit. Only signed, architecture-matched, allowlisted files
//! from beside this executable may be copied. Never edit shell startup files.
use super::*;
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature,
};
use russh_sftp::{
    client::{Config, RawSftpSession, error::Error as WireError},
    protocol::{FileAttributes as Attrs, OpenFlags, StatusCode},
};
use sha2::{Digest, Sha256};
use std::path::Path;
const KEY: [u8; 32] = [
    202, 214, 221, 66, 44, 115, 69, 63, 143, 231, 217, 210, 34, 84, 186, 94, 242, 47, 105, 100,
    157, 4, 205, 105, 12, 161, 160, 99, 74, 230, 33, 233,
];
const DIR: &str = ".portico-tools-3.8a";
const TERMS: [&str; 5] = [
    "terminfo/s/screen",
    "terminfo/s/screen-256color",
    "terminfo/t/tmux",
    "terminfo/t/tmux-256color",
    "terminfo/x/xterm-256color",
];
fn local() -> Result<PathBuf> {
    Ok(std::env::current_exe()?
        .parent()
        .ok_or_else(invalid)?
        .join("Portico-Tools"))
}
fn limited(p: &Path, max: u64) -> Result<Vec<u8>> {
    if !p.symlink_metadata()?.is_file() || p.metadata()?.len() > max {
        return Err(Error::StageUnconfirmed);
    }
    let mut data = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(std::fs::File::open(p)?, max + 1),
        &mut data,
    )?;
    if data.len() as u64 > max {
        return Err(Error::StageUnconfirmed);
    }
    Ok(data)
}
fn signed(root: &Path) -> Result<String> {
    let content = limited(&root.join("SHA256SUMS"), 8192)?;
    let sig = limited(&root.join("SHA256SUMS.sig"), 64)?;
    signature::UnparsedPublicKey::new(&signature::ED25519, KEY)
        .verify(&content, &sig)
        .map_err(|_| Error::StageUnconfirmed)?;
    String::from_utf8(content).map_err(|_| Error::StageUnconfirmed)
}
fn binary(arch: &str) -> Result<&'static str> {
    match arch {
        "x86_64" => Ok("linux-x86_64/tmux"),
        "aarch64" => Ok("linux-aarch64/tmux"),
        _ => Err(invalid()),
    }
}
pub(super) fn available(arch: &str) -> bool {
    local().is_ok_and(|root| {
        binary(arch).is_ok_and(|b| root.join(b).is_file()) && signed(&root).is_ok()
    })
}
fn kit(root: &Path, arch: &str) -> Result<Vec<(&'static str, Vec<u8>)>> {
    let bin = binary(arch)?;
    let list = signed(root)?;
    let mut result = Vec::new();
    for name in TERMS.into_iter().chain([bin]) {
        let data = limited(
            &root.join(name),
            if name == bin { 8 * 1024 * 1024 } else { 65536 },
        )?;
        let hex = Sha256::digest(&data)
            .iter()
            .fold(String::new(), |mut out, b| {
                use std::fmt::Write;
                let _ = write!(out, "{b:02x}");
                out
            });
        let expected = format!("{hex}  {name}");
        if !list.lines().any(|l| l == expected) {
            return Err(Error::StageUnconfirmed);
        }
        result.push((if name == bin { "tmux" } else { name }, data));
    }
    Ok(result)
}
async fn absent(raw: &RawSftpSession, name: &str) -> Result<()> {
    match raw.lstat(name).await {
        Err(WireError::Status(s)) if s.status_code == StatusCode::NoSuchFile => Ok(()),
        Ok(_) => Err(Error::DestinationExists),
        Err(e) => Err(e.into()),
    }
}
async fn check(raw: &RawSftpSession, name: &str, is_dir: bool) -> Result<()> {
    let attr = raw.lstat(name).await?.attrs;
    if attr.permissions.is_none_or(|p| p & 0o7077 != 0)
        || !(if is_dir {
            attr.file_type().is_dir()
        } else {
            attr.file_type().is_file()
        })
    {
        return Err(Error::StageNotPrivate);
    }
    Ok(())
}
fn matches_fragment(remaining: &[u8], want: usize, data: &[u8]) -> bool {
    !data.is_empty() && data.len() <= want && remaining.starts_with(data)
}
async fn put(
    raw: &RawSftpSession,
    name: &str,
    bytes: &[u8],
    owned: &mut Vec<String>,
) -> Result<()> {
    let h = raw
        .open(
            name,
            OpenFlags::WRITE | OpenFlags::READ | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            Attrs {
                permissions: Some(0o600),
                ..Default::default()
            },
        )
        .await?
        .handle;
    owned.push(name.into());
    let result = async {
        check(raw, name, false).await?;
        for (i, chunk) in bytes.chunks(32768).enumerate() {
            raw.write(&h, i as u64 * 32768, chunk.to_vec()).await?;
        }
        if raw.fstat(&h).await?.attrs.size != Some(bytes.len() as u64) {
            return Err(Error::StageUnconfirmed);
        }
        let mut pos = 0;
        while pos < bytes.len() {
            let want = (bytes.len() - pos).min(32768);
            let data = raw.read(&h, pos as u64, want as u32).await?.data;
            if !matches_fragment(&bytes[pos..], want, &data) {
                return Err(Error::StageUnconfirmed);
            }
            pos += data.len();
        }
        // Check the open file again before making a verified prefix executable.
        if raw.fstat(&h).await?.attrs.size != Some(bytes.len() as u64) {
            return Err(Error::StageUnconfirmed);
        }
        if name.ends_with("/tmux") {
            raw.fsetstat(
                &h,
                Attrs {
                    permissions: Some(0o700),
                    ..Default::default()
                },
            )
            .await?;
        }
        check(raw, name, false).await?;
        Ok(())
    }
    .await;
    let close = raw.close(&h).await;
    result?;
    close?;
    Ok(())
}
async fn install(
    raw: &RawSftpSession,
    files: Vec<(&'static str, Vec<u8>)>,
    home: &str,
) -> Result<()> {
    let names = raw.realpath(".").await?.files;
    if names.len() != 1
        || names[0].filename.as_bytes() != home.as_bytes()
        || !home.starts_with('/')
        || home == "/"
        || home.chars().any(char::is_control)
    {
        return Err(Error::InvalidRemotePath);
    }
    let a = raw.lstat(home).await?.attrs;
    if !a.file_type().is_dir() || a.permissions.is_none_or(|p| p & 0o022 != 0) {
        return Err(Error::StageNotPrivate);
    }
    let dest = format!("{home}/{DIR}");
    absent(raw, &dest).await?;
    let mut nonce = [0; 16];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| invalid())?;
    let stage = format!("{home}/.portico-stage-{:032x}", u128::from_le_bytes(nonce));
    let mut dirs = Vec::new();
    let mut owned = Vec::new();
    let result = async {
        for suffix in ["", "/terminfo", "/terminfo/s", "/terminfo/t", "/terminfo/x"] {
            let path = format!("{stage}{suffix}");
            raw.mkdir(
                path.as_str(),
                Attrs {
                    permissions: Some(0o700),
                    ..Default::default()
                },
            )
            .await?;
            dirs.push(path.clone());
            check(raw, &path, true).await?;
        }
        for (name, bytes) in files {
            put(raw, &format!("{stage}/{name}"), &bytes, &mut owned).await?;
        }
        absent(raw, &dest).await?;
        raw.rename(stage.as_str(), dest.as_str()).await?;
        Ok::<_, Error>(())
    }
    .await;
    if result.is_err() {
        for p in owned.iter().rev() {
            let _ = raw.remove(p.as_str()).await;
        }
        for d in dirs.iter().rev() {
            let _ = raw.rmdir(d.as_str()).await;
        }
    }
    result
}
impl Session {
    /// Only after explicit user confirmation. Uses a short-lived independent
    /// SFTP channel; no privileged commands, system packages or global config.
    pub async fn deploy_mux_tools(&self, arch: &str) -> Result<()> {
        let m = self.mux_probe().await?;
        if m.arch != arch || m.engines.contains(&Engine::Portable) {
            return Err(Error::EntryChanged);
        }
        let arch = arch.to_owned();
        let files = tokio::task::spawn_blocking(move || kit(&local()?, &arch))
            .await
            .map_err(|_| invalid())??;
        let (code, home) = self.mux_exec(r#"printf '%s' "$HOME""#).await?;
        if code != 0 {
            return Err(Error::InvalidRemotePath);
        }
        let permit = self
            .probe_slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Limit("Tools busy"))?;
        let channel = control("open tools channel", self.handle.channel_open_session()).await?;
        let mut channel = ManagedChannel(Some((channel, permit)));
        control("tools SFTP", channel.request_subsystem(true, "sftp")).await?;
        channel_reply(&mut channel, "tools SFTP").await?;
        let (ch, slot) = channel.0.take().ok_or_else(invalid)?;
        let raw = RawSftpSession::new_with_config(
            ch.into_stream(),
            Config {
                max_packet_len: 256 * 1024,
                max_concurrent_reads: 1,
                max_concurrent_writes: 1,
                ..Default::default()
            },
        );
        if control("init tools", raw.init()).await?.version != 3 {
            return Err(Error::SftpProtocol);
        }
        let result = timeout(Duration::from_secs(300), install(&raw, files, &home))
            .await
            .map_err(|_| Error::Timeout("upload tools"))?;
        let _ = raw.close_session();
        drop(raw);
        drop(slot);
        result?;
        let (rc, v) = self.mux_exec(&format!("{PORTABLE} -V")).await?;
        if rc != 0 || v.trim() != "tmux 3.8a" {
            return Err(Error::StageUnconfirmed);
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tools_readback_requires_a_nonempty_prefix_of_the_requested_slice() {
        let bytes = vec![1; 40_000];
        assert!(matches_fragment(&bytes, 32768, &bytes[..32768]));
        assert!(matches_fragment(&bytes, 32768, &[1]));
        assert!(!matches_fragment(&bytes, 32768, &[]));
        assert!(!matches_fragment(&bytes, 32768, &bytes[..32769]));
        assert!(matches_fragment(&bytes[39998..], 2, &[1, 1]));
        assert!(!matches_fragment(&bytes[39998..], 2, &[1, 2]));
        assert!(!matches_fragment(&bytes[39998..], 2, &[1, 1, 1]));
    }

    #[tokio::test]
    async fn tools_readback_rechecks_length_before_granting_execute_and_closes_on_growth() {
        use russh_sftp::{
            protocol::{self, Data, Handle, SftpHandle, Status},
            server,
        };
        use std::{result::Result as StdResult, sync::mpsc};

        struct Peer {
            grow: bool,
            bytes: Vec<u8>,
            events: mpsc::Sender<&'static str>,
        }
        impl Peer {
            fn attrs(&self, id: u32) -> protocol::Attrs {
                protocol::Attrs {
                    id,
                    attrs: Attrs {
                        size: Some(self.bytes.len() as u64),
                        permissions: Some(0o100600),
                        ..Default::default()
                    },
                }
            }
        }
        impl server::Handler for Peer {
            type Error = StatusCode;
            fn unimplemented(&self) -> StatusCode {
                StatusCode::Failure
            }
            async fn open(
                &mut self,
                id: u32,
                _: String,
                _: OpenFlags,
                _: Attrs,
            ) -> StdResult<Handle, StatusCode> {
                Ok(Handle {
                    id,
                    handle: "stage".into(),
                })
            }
            async fn lstat(
                &mut self,
                id: u32,
                _: String,
            ) -> StdResult<protocol::Attrs, StatusCode> {
                self.events.send("path").unwrap();
                Ok(self.attrs(id))
            }
            async fn write(
                &mut self,
                _: u32,
                _: SftpHandle,
                offset: u64,
                bytes: Vec<u8>,
            ) -> StdResult<Status, StatusCode> {
                assert_eq!(offset, 0);
                self.bytes = bytes;
                Err(StatusCode::Ok)
            }
            async fn fstat(
                &mut self,
                id: u32,
                h: SftpHandle,
            ) -> StdResult<protocol::Attrs, StatusCode> {
                assert_eq!(h.as_bytes(), b"stage");
                self.events.send("size").unwrap();
                Ok(self.attrs(id))
            }
            async fn read(
                &mut self,
                id: u32,
                _: SftpHandle,
                offset: u64,
                len: u32,
            ) -> StdResult<Data, StatusCode> {
                assert_eq!((offset, len), (0, 3));
                self.events.send("read").unwrap();
                let data = self.bytes.clone();
                if self.grow {
                    self.bytes.push(1);
                }
                Ok(Data { id, data })
            }
            async fn fsetstat(
                &mut self,
                _: u32,
                h: SftpHandle,
                attrs: Attrs,
            ) -> StdResult<Status, StatusCode> {
                assert_eq!(h.as_bytes(), b"stage");
                assert_eq!(attrs.permissions, Some(0o700));
                self.events.send("mode").unwrap();
                Err(StatusCode::Ok)
            }
            async fn close(&mut self, _: u32, h: SftpHandle) -> StdResult<Status, StatusCode> {
                assert_eq!(h.as_bytes(), b"stage");
                self.events.send("close").unwrap();
                Err(StatusCode::Ok)
            }
        }
        for grow in [true, false] {
            let (client, server) = tokio::io::duplex(1024);
            let (events, rx) = mpsc::channel();
            server::run(
                server,
                Peer {
                    grow,
                    bytes: vec![],
                    events,
                },
            )
            .await;
            let raw = RawSftpSession::new_with_config(client, Config::default());
            raw.init().await.unwrap();
            let mut owned = Vec::new();
            let result = put(&raw, "/kit/tmux", b"abc", &mut owned).await;
            assert_eq!(owned, ["/kit/tmux"]);
            let trace = rx.try_iter().collect::<Vec<_>>();
            if grow {
                assert!(matches!(result, Err(Error::StageUnconfirmed)), "{trace:?}");
                assert_eq!(trace, ["path", "size", "read", "size", "close"]);
            } else {
                result.unwrap();
                assert_eq!(
                    trace,
                    ["path", "size", "read", "size", "mode", "path", "close"]
                );
            }
        }
    }

    #[test]
    fn refuses_unknown_cpu_and_unsigned_manifests() {
        let d = tempfile::tempdir().unwrap();
        assert!(binary("../../amd64").is_err());
        std::fs::write(d.path().join("SHA256SUMS"), b"invalid").unwrap();
        std::fs::write(d.path().join("SHA256SUMS.sig"), [0; 64]).unwrap();
        assert!(matches!(signed(d.path()), Err(Error::StageUnconfirmed)));
    }
}
