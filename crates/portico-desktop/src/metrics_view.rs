//! Text of the host-metrics strip. Pure formatting: every number states what it
//! is, and a counter the client did not read stays `—`, never `0`.
use portico_model::{Language, MetricsState};

/// `1.5` with the language's decimal separator and `frac` fraction digits.
fn number(value: f64, lang: Language, frac: usize) -> String {
    let text = format!("{value:.frac$}");
    match lang {
        Language::Ru => text.replace('.', ","),
        Language::En => text,
    }
}

fn unit(total: u64, lang: Language) -> (f64, &'static str) {
    const GIB: u64 = 1 << 30;
    if total < GIB {
        (1048576.0, lang.text("МиБ", "MiB"))
    } else {
        (1073741824.0, lang.text("ГиБ", "GiB"))
    }
}

pub fn cpu(state: &MetricsState) -> String {
    match state {
        MetricsState::Live(sample) => sample
            .cpu
            .map(|p| format!("{p}%"))
            .unwrap_or_else(|| "—".into()),
        _ => "—".into(),
    }
}

pub fn memory(state: &MetricsState, lang: Language) -> String {
    let MetricsState::Live(sample) = state else {
        return "—".into();
    };
    let Some(mem) = sample.memory else {
        return "—".into();
    };
    let (div, suffix) = unit(mem.total, lang);
    let used = mem
        .used
        .map(|u| number(u as f64 / div, lang, 1))
        .unwrap_or_else(|| "—".into());
    format!(
        "{used} / {} {suffix}",
        number(mem.total as f64 / div, lang, 1)
    )
}

pub fn disk(state: &MetricsState) -> String {
    match state {
        MetricsState::Live(sample) => sample
            .disk
            .map(|d| format!("{}%", d.pct))
            .unwrap_or_else(|| "—".into()),
        _ => "—".into(),
    }
}

pub fn uptime(state: &MetricsState, lang: Language) -> String {
    let MetricsState::Live(sample) = state else {
        return "—".into();
    };
    let Some(seconds) = sample.uptime else {
        return "—".into();
    };
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let (d, h, m) = (
        lang.text("д", "d"),
        lang.text("ч", "h"),
        lang.text("м", "m"),
    );
    if hours >= 24 {
        format!("{}{d} {}{h}", hours / 24, hours % 24)
    } else if hours > 0 {
        format!("{hours}{h} {}{m}", minutes % 60)
    } else {
        format!("{minutes}{m}")
    }
}

/// Why the strip has no numbers. `None` for a live sample.
pub fn message(state: &MetricsState, lang: Language) -> Option<&'static str> {
    match state {
        MetricsState::Live(_) => None,
        MetricsState::Opening => Some(lang.text("Получение показателей…", "Reading host metrics…")),
        MetricsState::Unavailable => {
            Some(lang.text("Счётчики Linux недоступны", "Linux counters unavailable"))
        }
        MetricsState::Sftp => Some(lang.text("Нет доступа к SFTP", "SFTP unavailable")),
        MetricsState::Timeout => Some(lang.text("Сервер не ответил", "Host did not respond")),
        MetricsState::Ended => Some(lang.text("SSH-сеанс закрыт", "SSH session ended")),
    }
}

/// Hover card: source of every number, so a profile is never mistaken for a
/// measurement of the whole remote server.
pub fn detail(state: &MetricsState, lang: Language) -> String {
    let MetricsState::Live(sample) = state else {
        return message(state, lang).unwrap_or_default().to_owned();
    };
    let mut parts = vec![sample.info.os.clone().unwrap_or_else(|| "Linux".into())];
    if let Some(model) = &sample.info.model {
        parts.push(model.clone());
    }
    if let Some(cpus) = sample.info.cpus {
        parts.push(format!(
            "{}: {cpus}",
            lang.text("Логических CPU", "Logical CPUs")
        ));
    }
    if let Some(load) = sample.load {
        parts.push(format!(
            "{}: {}",
            lang.text("Средняя нагрузка за 1 мин", "1-min load average"),
            number(load, lang, 2)
        ));
    }
    parts.push(format!(
        "{}: {}",
        lang.text("В работе", "Uptime"),
        uptime(state, lang)
    ));
    parts.push("CPU: /proc/stat · RAM: /proc/meminfo · /: statvfs · uptime: /proc/uptime".into());
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use portico_model::{HostDisk, HostInfo, HostMemory, HostSample};

    fn live() -> MetricsState {
        MetricsState::Live(HostSample {
            cpu: Some(37),
            memory: Some(HostMemory {
                total: 16 * (1 << 30),
                used: Some(4 * (1 << 30)),
            }),
            disk: Some(HostDisk {
                total: 100,
                used: 60,
                available: 30,
                pct: 67,
            }),
            uptime: Some(3 * 3600 + 12 * 60 + 59),
            load: Some(0.75),
            info: HostInfo {
                os: Some("Ubuntu 24.04 LTS".into()),
                model: Some("Synthetic CPU".into()),
                cpus: Some(8),
            },
        })
    }

    #[test]
    fn live_values_use_the_reference_units_and_separators() {
        let s = live();
        assert_eq!(cpu(&s), "37%");
        assert_eq!(memory(&s, Language::Ru), "4,0 / 16,0 ГиБ");
        assert_eq!(memory(&s, Language::En), "4.0 / 16.0 GiB");
        assert_eq!(disk(&s), "67%");
        assert_eq!(uptime(&s, Language::Ru), "3ч 12м");
        assert_eq!(uptime(&s, Language::En), "3h 12m");
        assert!(message(&s, Language::Ru).is_none());
        let card = detail(&s, Language::Ru);
        assert!(card.contains("Ubuntu 24.04 LTS"));
        assert!(card.contains("Логических CPU: 8"));
        assert!(card.contains("0,75"), "load keeps two digits: {card}");
    }

    #[test]
    fn missing_counters_are_dashes_never_zero() {
        let s = MetricsState::Live(HostSample::default());
        assert_eq!(cpu(&s), "—");
        assert_eq!(disk(&s), "—");
        assert_eq!(memory(&s, Language::Ru), "—");
        assert_eq!(uptime(&s, Language::Ru), "—");
    }

    #[test]
    fn memory_without_availability_keeps_the_total_and_hides_used() {
        let s = MetricsState::Live(HostSample {
            memory: Some(HostMemory {
                total: 512 * (1 << 20),
                used: None,
            }),
            ..HostSample::default()
        });
        assert_eq!(memory(&s, Language::En), "— / 512.0 MiB");
    }

    #[test]
    fn uptime_switches_units_at_a_day_and_messages_are_localised() {
        let day = MetricsState::Live(HostSample {
            uptime: Some(2 * 86400 + 5 * 3600),
            ..HostSample::default()
        });
        assert_eq!(uptime(&day, Language::Ru), "2д 5ч");
        assert_eq!(
            message(&MetricsState::Timeout, Language::Ru),
            Some("Сервер не ответил")
        );
        assert_eq!(
            message(&MetricsState::Unavailable, Language::En),
            Some("Linux counters unavailable")
        );
        assert_eq!(
            message(&MetricsState::Opening, Language::En),
            Some("Reading host metrics…")
        );
    }
}
