//! Fixed commands on independent channels of the already verified SSH session.
use super::*;
use portico_model::mux::{Engine, Inventory, Package, Target, valid_name};
mod tools;
const PROBE: &str = r#"printf 'PORTICO/1\n'; uname -s; uname -m; id -un; id -u; command -v tmux >/dev/null 2>&1 && echo tmux; command -v screen >/dev/null 2>&1 && echo screen; if command -v apt-get >/dev/null 2>&1; then echo apt; elif command -v dnf >/dev/null 2>&1; then echo dnf; fi; test -x "$HOME/.portico-tools-3.8a/tmux" && echo portable; echo END"#;
const PORTABLE: &str = r#"env TERMINFO="$HOME/.portico-tools-3.8a/terminfo" "$HOME/.portico-tools-3.8a/tmux" -L portico"#;
const LIST: &str =
    "list-sessions -F '#{session_id} #{session_created} #{session_attached} #{session_name}'";
fn invalid() -> Error {
    Error::InvalidTerminal
}
fn program(e: Engine) -> &'static str {
    match e {
        Engine::Tmux => "tmux",
        Engine::Screen => "screen",
        Engine::Portable => PORTABLE,
    }
}
fn metadata(text: &str) -> Result<Inventory> {
    let mut fields = text.lines();
    if fields.next() != Some("PORTICO/1") {
        return Err(invalid());
    }
    let os = fields.next().ok_or_else(invalid)?;
    let arch = fields.next().ok_or_else(invalid)?;
    let account = fields
        .next()
        .filter(|s| s.len() <= 128 && !s.chars().any(char::is_control))
        .ok_or_else(invalid)?;
    let uid = fields
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(invalid)?;
    let arch = match (os, arch) {
        ("Linux", "x86_64" | "amd64") => "x86_64",
        ("Linux", "aarch64" | "arm64") => "aarch64",
        _ => "",
    };
    let mut m = Inventory {
        account: account.to_owned(),
        arch: arch.into(),
        root: uid == 0,
        ..Default::default()
    };
    for f in fields.by_ref() {
        match f {
            "tmux" => m.engines.push(Engine::Tmux),
            "screen" => m.engines.push(Engine::Screen),
            "portable" => m.engines.push(Engine::Portable),
            "apt" => m.package = Package::Apt,
            "dnf" => m.package = Package::Dnf,
            "END" => return Ok(m),
            _ => return Err(invalid()),
        }
    }
    Err(invalid())
}
fn screen_id(s: &str) -> bool {
    s.split_once('.').is_some_and(|(pid, label)| {
        pid.parse::<u32>().is_ok_and(|n| n > 0)
            && !label.is_empty()
            && s.len() <= 128
            && label
                .chars()
                .all(|x| x.is_alphanumeric() || matches!(x, '-' | '_' | '.'))
    })
}
fn parse(engine: Engine, text: &str) -> Vec<Target> {
    text.lines()
        .filter_map(|line| {
            if line.len() > 1024 {
                return None;
            }
            if engine == Engine::Screen {
                let s = line.trim();
                let id = s.split_whitespace().next()?;
                if !screen_id(id) || (!s.ends_with("(Detached)") && !s.ends_with("(Attached)")) {
                    return None;
                }
                Some(Target {
                    engine,
                    id: id.to_string(),
                    label: id.split_once('.')?.1.to_owned(),
                    created: 0,
                    occupied: s.ends_with("(Attached)"),
                })
            } else {
                let mut parts = line.splitn(4, ' ');
                let id = parts.next()?.strip_prefix('$')?.parse::<u64>().ok()?;
                let created = parts.next()?.parse().ok()?;
                let clients = parts.next()?.parse::<u32>().ok()?;
                let label = parts.next()?;
                if label.is_empty() || label.chars().any(char::is_control) {
                    return None;
                }
                Some(Target {
                    engine,
                    id: id.to_string(),
                    label: label.into(),
                    created,
                    occupied: clients != 0,
                })
            }
        })
        .take(128)
        .collect()
}
fn create(engine: Engine, name: &str) -> Result<String> {
    if !valid_name(name) {
        return Err(Error::InvalidBasename);
    }
    Ok(if engine == Engine::Screen {
        format!("exec screen -S '{name}'")
    } else {
        format!("exec {} new-session -s '{name}'", program(engine))
    })
}
fn attach(t: &Target) -> Result<String> {
    if t.engine == Engine::Screen {
        if t.occupied || !screen_id(&t.id) {
            return Err(invalid());
        }
        return Ok(format!("exec screen -r '{}'", t.id));
    }
    let id = t.id.parse::<u64>().map_err(|_| invalid())?;
    let view = if t.occupied { "-r " } else { "" };
    Ok(format!(
        "exec {} attach-session {view}-t '${id}'",
        program(t.engine)
    ))
}
fn package_command(e: Engine, p: Package, root: bool) -> Result<String> {
    let utility = match e {
        Engine::Tmux => "tmux",
        Engine::Screen => "screen",
        _ => return Err(invalid()),
    };
    let manager = match p {
        Package::Apt => "apt-get",
        Package::Dnf => "dnf",
        _ => return Err(invalid()),
    };
    Ok(format!(
        "exec {}{manager} install {utility}",
        if root { "" } else { "sudo " }
    ))
}
impl Session {
    async fn mux_exec(&self, cmd: &str) -> Result<(u32, String)> {
        let permit = self
            .probe_slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Limit("SSH probe busy"))?;
        control("query terminal sessions", async {
            let mut channel =
                ManagedChannel(Some((self.handle.channel_open_session().await?, permit)));
            channel.exec(true, cmd.as_bytes().to_vec()).await?;
            channel_reply(&mut channel, "session query").await?;
            let mut bytes = Vec::new();
            let mut rc = None;
            let mut budget = 65536usize;
            loop {
                match channel.wait().await {
                    Some(ChannelMsg::Data { data }) => {
                        budget = budget
                            .checked_sub(data.len())
                            .ok_or(Error::Limit("session list"))?;
                        bytes.extend_from_slice(&data);
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        budget = budget
                            .checked_sub(data.len())
                            .ok_or(Error::Limit("diagnostic"))?;
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => rc = Some(exit_status),
                    None | Some(ChannelMsg::Close) => break,
                    Some(ChannelMsg::ExitSignal { .. }) => return Err(invalid()),
                    _ => {}
                }
            }
            channel.0.take();
            Ok::<_, Error>((
                rc.ok_or_else(invalid)?,
                String::from_utf8(bytes).map_err(|_| invalid())?,
            ))
        })
        .await
    }
    async fn mux_list(&self, engine: Engine) -> Result<Vec<Target>> {
        let command = if engine == Engine::Screen {
            "LC_ALL=C screen -ls".to_owned()
        } else {
            format!("{} {LIST}", program(engine))
        };
        let (rc, data) = self.mux_exec(&command).await?;
        let rows = parse(engine, &data);
        if (rc > 1 && !matches!(engine, Engine::Screen))
            || (engine == Engine::Screen
                && rows.is_empty()
                && !data.contains("No Sockets")
                && !data.contains("No screen session"))
        {
            return Err(invalid());
        }
        Ok(rows)
    }
    async fn mux_probe(&self) -> Result<Inventory> {
        let (code, text) = self.mux_exec(PROBE).await?;
        if code != 0 {
            return Err(invalid());
        }
        metadata(&text)
    }
    pub async fn mux_inventory(&self) -> Result<Inventory> {
        let mut m = self.mux_probe().await?;
        for engine in m.engines.clone() {
            match self.mux_list(engine).await {
                Ok(rows) => m.rows.extend(rows),
                Err(_) => m.warning = true,
            }
        }
        m.tools = tools::available(&m.arch);
        Ok(m)
    }
    async fn mux_pty(&self, command: String, sz: TerminalSize) -> Result<Pty> {
        sz.check()?;
        let permit = self
            .mux_slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Limit("background terminal busy"))?;
        let channel = control(
            "open background terminal",
            self.handle.channel_open_session(),
        )
        .await?;
        let mut channel = ManagedChannel(Some((channel, permit)));
        control(
            "background PTY",
            channel.request_pty(
                true,
                "xterm-256color",
                sz.cols,
                sz.rows,
                sz.pixel_width,
                sz.pixel_height,
                &[],
            ),
        )
        .await?;
        channel_reply(&mut channel, "background PTY").await?;
        control(
            "start terminal client",
            channel.exec(true, command.into_bytes()),
        )
        .await?;
        channel_reply(&mut channel, "terminal client").await?;
        Ok(Pty { channel })
    }
    pub async fn mux_create(&self, e: Engine, name: &str, sz: TerminalSize) -> Result<Pty> {
        self.mux_pty(create(e, name)?, sz).await
    }
    pub async fn mux_attach(&self, t: &Target, sz: TerminalSize) -> Result<Pty> {
        let rows = self.mux_list(t.engine).await?;
        let mut matches = rows.iter().filter(|row| row.id == t.id);
        if matches.next() != Some(t) || matches.next().is_some() {
            return Err(Error::EntryChanged);
        }
        self.mux_pty(attach(t)?, sz).await
    }
    pub async fn mux_install(
        &self,
        e: Engine,
        p: Package,
        root: bool,
        sz: TerminalSize,
    ) -> Result<Pty> {
        let m = self.mux_probe().await?;
        if p != m.package || root != m.root || m.engines.contains(&e) {
            return Err(Error::EntryChanged);
        }
        self.mux_pty(package_command(e, p, root)?, sz).await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_safe_remote_targets() {
        let mut t = parse(
            Engine::Tmux,
            "$3 33 2 Книга\n$4 1 0 test 2\n$0a 1 0 ignored\n",
        );
        assert_eq!(t.len(), 2);
        assert_eq!(
            attach(&t[0]).unwrap(),
            "exec tmux attach-session -r -t '$3'"
        );
        t[0].id = "3;touch".into();
        assert!(attach(&t[0]).is_err());
        let screen = parse(
            Engine::Screen,
            " 123.log (Detached)\n 5.bad;id (Detached)\n 6.work (Attached)\n",
        );
        assert_eq!(screen.len(), 2);
        assert!(attach(&screen[1]).is_err());
        assert_eq!(attach(&screen[0]).unwrap(), "exec screen -r '123.log'");
        assert!(create(Engine::Screen, "bad' ;").is_err());
    }
    #[test]
    fn probe_denied_is_not_absence() {
        assert!(metadata("").is_err());
        assert!(metadata("PORTICO/1\nLinux\nx86_64\nadmin\n1000\n").is_err());
        assert_eq!(
            metadata("PORTICO/1\nLinux\nx86_64\nuser\n1000\napt\nEND\n")
                .unwrap()
                .package,
            Package::Apt
        );
        assert_eq!(
            package_command(Engine::Tmux, Package::Apt, false).unwrap(),
            "exec sudo apt-get install tmux"
        );
        assert_eq!(
            package_command(Engine::Screen, Package::Dnf, true).unwrap(),
            "exec dnf install screen"
        );
        assert!(package_command(Engine::Portable, Package::Dnf, false).is_err());
    }
}
