//! Narrow commands for user-owned server terminals. No general exec API.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Engine {
    Tmux,
    Portable,
    Screen,
}
impl Engine {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tmux => "tmux",
            Self::Portable => "tmux · Portico",
            Self::Screen => "screen",
        }
    }
}
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Package {
    Apt,
    Dnf,
    #[default]
    None,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub engine: Engine,
    pub id: String,
    pub label: String,
    pub created: u64,
    pub occupied: bool,
}
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Inventory {
    pub engines: Vec<Engine>,
    pub rows: Vec<Target>,
    pub package: Package,
    pub root: bool,
    pub arch: String,
    pub account: String,
    pub tools: bool,
    pub warning: bool,
}
impl Inventory {
    pub fn preferred(&self) -> Option<Engine> {
        [Engine::Tmux, Engine::Portable, Engine::Screen]
            .into_iter()
            .find(|t| self.engines.contains(t))
    }
}
pub enum Request {
    Refresh,
    Create {
        engine: Engine,
        name: String,
    },
    Attach(Target),
    Detach,
    Install {
        engine: Engine,
        package: Package,
        root: bool,
    },
    Deploy {
        arch: String,
    },
    Keys {
        token: u64,
        bytes: Vec<u8>,
    },
    Resize {
        token: u64,
        cols: u16,
        rows: u16,
    },
}
pub enum Reply {
    Ready,
    Inventory(Inventory),
    Opened {
        token: u64,
        label: String,
        readonly: bool,
        installer: bool,
    },
    Output {
        token: u64,
        bytes: Vec<u8>,
    },
    Closed {
        token: u64,
        code: Option<u32>,
    },
    Error(String),
}
/// Names are data, never a shell fragment or tmux format. Session IDs from
/// an untrusted peer are checked independently by the transport.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(char::is_alphanumeric)
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_and_preference() {
        for s in ["данные-1", "Build_2", "2026"] {
            assert!(valid_name(s));
        }
        for s in ["", "-x", "A;B", "a b", "a\nb", "a:b", "$(x)", "#(id)"] {
            assert!(!valid_name(s));
        }
        let mut i = Inventory::default();
        assert_eq!(i.preferred(), None);
        i.engines.push(Engine::Screen);
        assert_eq!(i.preferred(), Some(Engine::Screen));
        i.engines.push(Engine::Portable);
        assert_eq!(i.preferred(), Some(Engine::Portable));
        i.engines.push(Engine::Tmux);
        assert_eq!(i.preferred(), Some(Engine::Tmux));
    }
}
