use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdout, Command, Stdio},
    time::Duration,
};
pub struct Peer {
    child: Child,
    out: BufReader<ChildStdout>,
    pub port: u16,
    pub fp: String,
    key: portico_model::SecretText,
}
impl Peer {
    pub fn new(port: Option<u16>) -> Self {
        Self::new_flags(port, &[])
    }
    pub fn new_flags(port: Option<u16>, flags: &[&str]) -> Self {
        let node = std::env::var_os("PORTICO_QA_NODE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                if cfg!(windows) {
                    PathBuf::from("C:/Program Files/nodejs/node.exe")
                } else {
                    PathBuf::from("node")
                }
            });
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../portico-ssh/tests/fixture.cjs");
        let mut cmd = Command::new(node);
        cmd.env_clear().arg(fixture);
        for flag in flags {
            cmd.arg(flag);
        }
        for k in [
            "SystemRoot",
            "WINDIR",
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
            "PATH",
            "PORTICO_QA_SSH2",
            "PORTICO_QA_NODE_PTY",
        ] {
            if let Some(v) = std::env::var_os(k) {
                cmd.env(k, v);
            }
        }
        if let Some(p) = port {
            cmd.args(["--listen-port", &p.to_string()]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("own SSH QA peer");
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = || {
            let mut b = String::new();
            assert_ne!(out.read_line(&mut b).unwrap(), 0);
            b.trim_end().to_owned()
        };
        let port = line().parse().unwrap();
        let fp = line();
        let key = portico_model::SecretText::new(line().replace("\\n", "\n"));
        Self {
            child,
            out,
            port,
            fp,
            key,
        }
    }
    pub fn save_test_identity(&self, path: &std::path::Path) {
        std::fs::write(path, self.key.expose()).unwrap();
    }
    pub fn request(&mut self, c: &str) {
        let w = self.child.stdin.as_mut().unwrap();
        w.write_all(c.as_bytes()).unwrap();
        w.write_all(b"\n").unwrap();
        w.flush().unwrap();
    }
    pub fn status(&mut self) -> Value {
        self.request("status");
        let mut s = String::new();
        assert_ne!(self.out.read_line(&mut s).unwrap(), 0);
        serde_json::from_str(&s).unwrap()
    }
    /// Send one fixture command and read its single response line.
    pub fn line(&mut self, c: &str) -> String {
        self.request(c);
        let mut s = String::new();
        assert_ne!(self.out.read_line(&mut s).unwrap(), 0);
        s.trim_end().to_owned()
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        if let Some(mut w) = self.child.stdin.take() {
            let _ = w.write_all(b"quit\n");
        }
        for _ in 0..80 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
