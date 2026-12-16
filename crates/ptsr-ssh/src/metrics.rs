//! Fixed read-only host counters over the connection's SFTP channel.
//!
//! The transport reads only the paths listed in [`FILES`]; no command, path or
//! shell is accepted from the UI. Missing or unparsable counters stay `None`
//! and are shown as unknown, never as zero.

/// Remote inputs and their hard read cap. `procfs` reports size 0, so the
/// length comes from the cap instead of `stat`.
pub(crate) const FILES: MetricsFiles = MetricsFiles {
    stat: ("/proc/stat", 512),
    mem: ("/proc/meminfo", 4096),
    uptime: ("/proc/uptime", 96),
    load: ("/proc/loadavg", 96),
    os: ("/etc/os-release", 1536),
    model: ("/proc/cpuinfo", 4096),
    cpus: ("/sys/devices/system/cpu/online", 512),
};

pub(crate) struct MetricsFiles {
    pub stat: (&'static str, usize),
    pub mem: (&'static str, usize),
    pub uptime: (&'static str, usize),
    pub load: (&'static str, usize),
    pub os: (&'static str, usize),
    pub model: (&'static str, usize),
    pub cpus: (&'static str, usize),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostInfo {
    /// `PRETTY_NAME` as literal text, never sourced or executed.
    pub os: Option<String>,
    pub model: Option<String>,
    pub cpus: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    /// `total - MemAvailable`; `None` when the host does not report availability.
    pub used: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disk {
    pub total: u64,
    pub used: u64,
    pub available: u64,
    /// Whole percent of `used / (used + available)`, never a rounded-down sample.
    pub pct: u8,
}

/// One poll of a Linux host. Every field is optional: a non-Linux server, a
/// missing file and a malformed value are all "unknown", not zero.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sample {
    pub cpu: Option<u8>,
    pub memory: Option<Memory>,
    pub disk: Option<Disk>,
    pub uptime: Option<u64>,
    pub load: Option<f64>,
    pub info: HostInfo,
}

impl Sample {
    /// True when at least one live Linux counter was read; otherwise the host
    /// does not expose Linux counters and polling must stop. A root filesystem
    /// alone is not a Linux counter, as in the reference client.
    pub fn has_counters(&self) -> bool {
        self.cpu.is_some() || self.memory.is_some() || self.uptime.is_some() || self.load.is_some()
    }
}

fn int_text(text: &str) -> Option<u64> {
    let digits = text.strip_prefix('+').unwrap_or(text);
    if digits.is_empty() || digits.len() > 16 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The aggregate `cpu` line of `/proc/stat`: user, nice, system, idle, iowait,
/// irq, softirq, steal. Guest time is already part of user, so it is dropped.
pub fn cpu_ticks(text: &str) -> Option<[u64; 8]> {
    let line = text.lines().find(|line| {
        line.starts_with("cpu") && line.as_bytes().get(3).is_none_or(|b| *b == b' ')
    })?;
    let rest = line[3..].trim_start_matches([' ', '\t']);
    let mut ticks = [0u64; 8];
    let mut seen = 0;
    for (slot, field) in ticks.iter_mut().zip(rest.split_whitespace()) {
        *slot = int_text(field)?;
        seen += 1;
    }
    (seen >= 4).then_some(ticks)
}

/// Percentage busy between two samples: idle and iowait are excluded, as in
/// the reference client. A counter reset (negative delta) is unknown.
pub fn cpu_usage(previous: Option<[u64; 8]>, current: Option<[u64; 8]>) -> Option<u8> {
    let (a, b) = (previous?, current?);
    let mut delta = [0u64; 8];
    for (slot, (old, new)) in delta.iter_mut().zip(a.iter().zip(b.iter())) {
        *slot = new.checked_sub(*old)?;
    }
    let total: u64 = delta.iter().try_fold(0u64, |sum, v| sum.checked_add(*v))?;
    if total == 0 {
        return None;
    }
    let busy = total.checked_sub(delta[3])?.checked_sub(delta[4])?;
    Some(((busy as u128 * 100 + total as u128 / 2) / total as u128) as u8)
}

/// `MemTotal` and `MemAvailable` in bytes, from kB values.
pub fn memory(text: &str) -> Option<Memory> {
    let field = |key: &str| -> Option<u64> {
        let prefix = format!("{key}:");
        let line = text
            .lines()
            .find(|line| line.trim_start().starts_with(&prefix))?;
        let rest = line.trim_start()[prefix.len()..].trim();
        let number = rest.strip_suffix("kB")?.trim();
        int_text(number).and_then(|kb| kb.checked_mul(1024))
    };
    let total = field("MemTotal")?;
    if total == 0 {
        return None;
    }
    let used = field("MemAvailable")
        .filter(|available| *available <= total)
        .map(|available| total - available);
    Some(Memory { total, used })
}

/// Root-filesystem usage from `statvfs@openssh.com`; `None` when the server
/// does not support the extension or reports inconsistent numbers.
pub fn root_disk(
    fragment_size: u64,
    blocks: u64,
    blocks_free: u64,
    blocks_avail: u64,
) -> Option<Disk> {
    if blocks == 0 || fragment_size == 0 || blocks_free > blocks || blocks_avail > blocks_free {
        return None;
    }
    let total = blocks.checked_mul(fragment_size)?;
    let used_blocks = blocks - blocks_free;
    let used = used_blocks.checked_mul(fragment_size)?;
    let available = blocks_avail.checked_mul(fragment_size)?;
    let usable = used_blocks.checked_add(blocks_avail)?;
    if usable == 0 {
        return None;
    }
    let pct = ((used_blocks as u128 * 100).div_ceil(usable as u128)).min(100) as u8;
    Some(Disk {
        total,
        used,
        available,
        pct,
    })
}

fn decimal(text: &str) -> Option<f64> {
    let first = text.split_whitespace().next()?;
    let (whole, fraction) = match first.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (first, None),
    };
    if whole.is_empty()
        || whole.len() > 14
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction
            .is_some_and(|f| f.is_empty() || f.len() > 6 || !f.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    first.parse::<f64>().ok().filter(|v| v.is_finite())
}

pub fn load_one(text: &str) -> Option<f64> {
    decimal(text)
}

pub fn uptime(text: &str) -> Option<u64> {
    let seconds = decimal(text)?;
    (0.0..1e15)
        .contains(&seconds)
        .then_some(seconds.floor() as u64)
}

/// `0-3,5` style CPU list; ranges must be ordered and within the kernel limit.
pub fn online_cpus(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut previous: i64 = -1;
    let mut count: u64 = 0;
    let mut ranges = 0;
    for range in trimmed.split(',') {
        ranges += 1;
        if ranges > 256 {
            return None;
        }
        let (from, to) = match range.split_once('-') {
            Some((from, to)) => (parse_index(from)?, parse_index(to)?),
            None => {
                let one = parse_index(range)?;
                (one, one)
            }
        };
        if from as i64 <= previous || to < from || to > 262_143 {
            return None;
        }
        count += u64::from(to - from) + 1;
        previous = to as i64;
    }
    u32::try_from(count).ok().filter(|n| *n > 0)
}

fn parse_index(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 6 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Strip control and bidirectional overrides from server text before display.
fn label(text: &str) -> Option<String> {
    let cleaned: String = text
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.chars().take(96).collect())
}

pub fn describe(os: &str, cpu: &str, cpu_list: &str) -> HostInfo {
    let pretty = os
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .map(|value| value.trim())
        .map(|value| {
            let unquoted = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')));
            unquoted.unwrap_or(value).to_owned()
        });
    let model = cpu.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        matches!(key.trim(), "model name" | "Hardware").then(|| value.trim().to_owned())
    });
    HostInfo {
        os: pretty.as_deref().and_then(label),
        model: model.as_deref().and_then(label),
        cpus: online_cpus(cpu_list),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_usage_uses_deltas_and_ignores_idle_and_iowait() {
        let a = cpu_ticks("cpu  100 0 100 800 0 0 0 0\ncpu0 1 2 3 4\n").unwrap();
        assert_eq!(a, [100, 0, 100, 800, 0, 0, 0, 0]);
        // 200 busy of 300 ticks, 100 idle → 67% busy.
        let b = cpu_ticks("cpu 200 0 200 900 0 0 0 0\n").unwrap();
        assert_eq!(cpu_usage(Some(a), Some(b)), Some(67));
        assert_eq!(cpu_usage(None, Some(b)), None);
        assert_eq!(
            cpu_usage(Some(b), Some(a)),
            None,
            "counter reset is unknown"
        );
    }

    #[test]
    fn short_and_malformed_cpu_lines_are_unknown_not_zero() {
        assert_eq!(cpu_ticks("cpu 1 2\n"), None);
        assert_eq!(cpu_ticks("cpu 1 two 3 4\n"), None);
        assert_eq!(cpu_ticks("intr 1 2 3 4\n"), None);
        assert_eq!(
            cpu_ticks("cpu 5 0 5 0\n").unwrap(),
            [5, 0, 5, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn memory_requires_total_and_treats_absent_availability_as_unknown_used() {
        let m = memory("MemTotal:       16332800 kB\nMemFree: 1 kB\nMemAvailable:    8192000 kB\n")
            .unwrap();
        assert_eq!(m.total, 16_332_800 * 1024);
        assert_eq!(m.used, Some(8_140_800 * 1024));
        let no_available = memory("MemTotal: 1000 kB\n").unwrap();
        assert_eq!(no_available.used, None);
        assert!(memory("MemTotal: 0 kB\nMemAvailable: 0 kB\n").is_none());
        assert!(memory("MemTotal: 12 MB\n").is_none());
        assert!(memory("").is_none());
    }

    #[test]
    fn disk_percent_rounds_up_and_rejects_inconsistent_counters() {
        let d = root_disk(4096, 1000, 400, 300).unwrap();
        assert_eq!(
            (d.total, d.used, d.available),
            (4_096_000, 2_457_600, 1_228_800)
        );
        assert_eq!(d.pct, 67, "600/900 rounds up, not down");
        assert!(root_disk(0, 1000, 400, 300).is_none());
        assert!(root_disk(4096, 0, 0, 0).is_none());
        assert!(root_disk(4096, 100, 101, 0).is_none());
        assert!(root_disk(4096, 100, 50, 51).is_none());
        assert!(
            root_disk(4096, 100, 100, 0).is_none(),
            "no usable space is not 100%"
        );
    }

    #[test]
    fn uptime_and_load_accept_one_decimal_token_only() {
        assert_eq!(uptime("12345.67 900.1\n"), Some(12345));
        assert_eq!(load_one("0.42 0.30 0.20 1/100 42\n"), Some(0.42));
        assert_eq!(load_one("nan 0 0\n"), None);
        assert_eq!(uptime("abc\n"), None);
        assert_eq!(
            load_one("1.2345678\n"),
            None,
            "more than six fraction digits"
        );
        assert_eq!(uptime("-5\n"), None);
    }

    #[test]
    fn cpu_list_is_range_checked() {
        assert_eq!(online_cpus("0-3,8,10-11\n"), Some(7));
        assert_eq!(online_cpus("0-0"), Some(1));
        assert_eq!(online_cpus("3,1"), None);
        assert_eq!(online_cpus("0-"), None);
        assert_eq!(online_cpus("0-262144"), None);
        assert_eq!(online_cpus(""), None);
    }

    #[test]
    fn describe_keeps_literal_label_strips_quotes_and_hidden_overrides() {
        let os = "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n";
        let cpu = "processor\t: 0\nmodel name\t: AMD Ryzen 9 9950X 16-Core Processor\n";
        let info = describe(os, cpu, "0-15");
        assert_eq!(info.os.as_deref(), Some("Ubuntu 24.04.1 LTS"));
        assert_eq!(
            info.model.as_deref(),
            Some("AMD Ryzen 9 9950X 16-Core Processor")
        );
        assert_eq!(info.cpus, Some(16));

        let hostile = describe("PRETTY_NAME=\"A\u{202e}B\u{7}C\"\n", "", "0");
        assert_eq!(hostile.os.as_deref(), Some("ABC"));
        assert_eq!(hostile.model, None);
        assert_eq!(hostile.cpus, Some(1));

        let long = describe(&format!("PRETTY_NAME={}\n", "я".repeat(200)), "", "x");
        assert_eq!(long.os.unwrap().chars().count(), 96);
    }

    #[test]
    fn a_host_without_linux_counters_is_not_reported_as_zero() {
        let empty = Sample::default();
        assert!(!empty.has_counters());
        let partial = Sample {
            uptime: Some(0),
            ..Sample::default()
        };
        assert!(partial.has_counters());
        let disk_only = Sample {
            disk: Some(Disk {
                total: 1,
                used: 0,
                available: 1,
                pct: 0,
            }),
            ..Sample::default()
        };
        assert!(
            !disk_only.has_counters(),
            "a filesystem alone is not a host counter"
        );
    }
}
