use super::{Language, Protocol};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
pub enum SessionIcon {
    Terminal,
    Desktop,
    Console,
    Rack,
    Database,
    Router,
    Switch,
    Globe,
    Cloud,
    Shield,
    Key,
    Lock,
    Disk,
    Backup,
    Cluster,
    Cube,
    Lab,
    Code,
    Mail,
    Web,
    Chart,
    Gear,
    Star,
    Home,
}
impl SessionIcon {
    pub const ALL: [Self; 24] = [
        Self::Terminal,
        Self::Desktop,
        Self::Console,
        Self::Rack,
        Self::Database,
        Self::Router,
        Self::Switch,
        Self::Globe,
        Self::Cloud,
        Self::Shield,
        Self::Key,
        Self::Lock,
        Self::Disk,
        Self::Backup,
        Self::Cluster,
        Self::Cube,
        Self::Lab,
        Self::Code,
        Self::Mail,
        Self::Web,
        Self::Chart,
        Self::Gear,
        Self::Star,
        Self::Home,
    ];
    pub fn automatic(p: Protocol) -> Self {
        match p {
            Protocol::Ssh => Self::Terminal,
            Protocol::Rdp => Self::Desktop,
            Protocol::Telnet => Self::Console,
        }
    }
    pub fn name(self, l: Language) -> &'static str {
        match self {
            Self::Terminal => l.text("Терминал SSH", "SSH terminal"),
            Self::Desktop => l.text("Рабочий стол", "Remote desktop"),
            Self::Console => l.text("Консоль Telnet", "Telnet console"),
            Self::Rack => l.text("Серверная стойка", "Server rack"),
            Self::Database => l.text("База данных", "Database"),
            Self::Router => l.text("Маршрутизатор", "Router"),
            Self::Switch => l.text("Коммутатор", "Switch"),
            Self::Globe => l.text("Интернет", "Internet"),
            Self::Cloud => l.text("Облако", "Cloud"),
            Self::Shield => l.text("Защита", "Security"),
            Self::Key => l.text("Ключ", "Key"),
            Self::Lock => l.text("Замок", "Lock"),
            Self::Disk => l.text("Накопитель", "Drive"),
            Self::Backup => l.text("Резервная копия", "Backup"),
            Self::Cluster => l.text("Кластер", "Cluster"),
            Self::Cube => l.text("Контейнер", "Container"),
            Self::Lab => l.text("Лаборатория", "Lab"),
            Self::Code => l.text("Разработка", "Development"),
            Self::Mail => l.text("Почта", "Mail"),
            Self::Web => l.text("Веб-сервер", "Web server"),
            Self::Chart => l.text("Мониторинг", "Monitoring"),
            Self::Gear => l.text("Служба", "Service"),
            Self::Star => l.text("Избранное", "Favorite"),
            Self::Home => l.text("Домашний сервер", "Home server"),
        }
    }
}
