//! Syntax modes of the SFTP editor. Detection follows the frozen Electron
//! `CodePane`; highlighting is a bounded tokenizer that only chooses how the
//! draft is painted and never rewrites a byte of it.
use eframe::egui;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Text,
    Shell,
    PowerShell,
    Nginx,
    SshConfig,
    Ini,
    Toml,
    Json,
    Yaml,
    Python,
    Html,
    Xml,
    JavaScript,
    TypeScript,
}
impl Mode {
    pub(crate) const ALL: [Mode; 14] = [
        Mode::Text,
        Mode::Shell,
        Mode::PowerShell,
        Mode::Nginx,
        Mode::SshConfig,
        Mode::Ini,
        Mode::Toml,
        Mode::Json,
        Mode::Yaml,
        Mode::Python,
        Mode::Html,
        Mode::Xml,
        Mode::JavaScript,
        Mode::TypeScript,
    ];
    pub(crate) fn label(self) -> &'static str {
        match self {
            Mode::Text => "Text",
            Mode::Shell => "Shell",
            Mode::PowerShell => "PowerShell",
            Mode::Nginx => "Nginx",
            Mode::SshConfig => "SSH config",
            Mode::Ini => "INI",
            Mode::Toml => "TOML",
            Mode::Json => "JSON",
            Mode::Yaml => "YAML",
            Mode::Python => "Python",
            Mode::Html => "HTML",
            Mode::Xml => "XML",
            Mode::JavaScript => "JavaScript",
            Mode::TypeScript => "TypeScript",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Class {
    Comment,
    Str,
    Number,
    Keyword,
    Key,
    Var,
}
impl Class {
    fn color(self, dark: bool) -> egui::Color32 {
        let rgb = match (self, dark) {
            (Class::Comment, true) => 0x6a9955,
            (Class::Comment, false) => 0x008000,
            (Class::Str, true) => 0xce9178,
            (Class::Str, false) => 0xa31515,
            (Class::Number, true) => 0xb5cea8,
            (Class::Number, false) => 0x098658,
            (Class::Keyword, true) => 0x569cd6,
            (Class::Keyword, false) => 0x0000ff,
            (Class::Key, true) => 0x9cdcfe,
            (Class::Key, false) => 0x0451a5,
            (Class::Var, true) => 0xd7ba7d,
            (Class::Var, false) => 0x795e26,
        };
        egui::Color32::from_rgb(
            (rgb >> 16) as u8,
            ((rgb >> 8) & 0xff) as u8,
            (rgb & 0xff) as u8,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Span {
    pub start: usize,
    pub end: usize,
    pub class: Class,
}

/// Exact SSH configuration names take precedence over directory heuristics.
pub(crate) fn detect(path: &str, text: &str) -> Mode {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if matches!(name.as_str(), "ssh_config" | "sshd_config") {
        return Mode::SshConfig;
    }
    if name == "nginx.conf" || path.contains("/nginx/") {
        return Mode::Nginx;
    }
    let script = first_line(text).filter(|l| l.starts_with("#!"));
    if matches!(
        name.as_str(),
        ".bashrc" | ".profile" | ".zshrc" | ".bash_profile"
    ) || script.is_some_and(shell_shebang)
    {
        return Mode::Shell;
    }
    if script.is_some_and(|l| l.contains("python")) {
        return Mode::Python;
    }
    match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("sh" | "bash") => Mode::Shell,
        Some("ps1" | "psm1") => Mode::PowerShell,
        Some("ini" | "properties" | "service" | "socket") => Mode::Ini,
        Some("toml") => Mode::Toml,
        Some("json") => Mode::Json,
        Some("yaml" | "yml") => Mode::Yaml,
        Some("py") => Mode::Python,
        Some("xml") => Mode::Xml,
        Some("html" | "htm") => Mode::Html,
        Some("js" | "mjs" | "cjs") => Mode::JavaScript,
        Some("ts") => Mode::TypeScript,
        _ => Mode::Text,
    }
}

fn first_line(text: &str) -> Option<&str> {
    text.strip_prefix('\u{feff}').unwrap_or(text).lines().next()
}

fn shell_shebang(line: &str) -> bool {
    ["bash", "zsh", "dash", "sh"].iter().any(|word| {
        line.match_indices(word).any(|(at, _)| {
            let before = line[..at].chars().next_back();
            let after = line[at + word.len()..].chars().next();
            !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                && !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    })
}

fn starts(b: &[u8], at: usize, mark: &[u8]) -> bool {
    b.len() >= at + mark.len() && &b[at..at + mark.len()] == mark
}

fn find(b: &[u8], from: usize, mark: &[u8]) -> Option<usize> {
    (from..=b.len().saturating_sub(mark.len())).find(|&at| starts(b, at, mark))
}

fn line_end(b: &[u8], from: usize) -> usize {
    b[from..]
        .iter()
        .position(|&c| c == b'\n')
        .map_or(b.len(), |n| from + n)
}
fn word_end(b: &[u8], from: usize) -> usize {
    let mut j = from;
    while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
        j += 1;
    }
    j
}
fn name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b':' | b'.')
}
fn word_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}
fn spaces(b: &[u8], mut j: usize) -> usize {
    while j < b.len() && matches!(b[j], b' ' | b'\t') {
        j += 1;
    }
    j
}
/// Quoted run starting at `at`; an unterminated string stops before the line
/// break (or at the end of the document for multi-line delimiters).
fn quoted(b: &[u8], at: usize, quote: u8, escape: u8, multiline: bool) -> usize {
    let mut j = at + 1;
    while j < b.len() {
        let c = b[j];
        if escape != 0 && c == escape {
            j += 2;
            continue;
        }
        if c == quote {
            return j + 1;
        }
        if !multiline && c == b'\n' {
            return j;
        }
        j += 1;
    }
    b.len()
}
fn number_end(b: &[u8], from: usize) -> usize {
    let mut j = from;
    while j < b.len() && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'.' | b'_')) {
        j += 1;
    }
    j
}

fn keywords(mode: Mode) -> &'static [&'static str] {
    match mode {
        Mode::Shell => &[
            "if", "then", "else", "elif", "fi", "for", "do", "done", "case", "esac", "while",
            "until", "function", "export", "local", "return", "set", "unset", "readonly", "shift",
            "continue", "break",
        ],
        Mode::PowerShell => &[
            "if", "else", "elseif", "foreach", "for", "while", "do", "switch", "function",
            "filter", "param", "return", "throw", "try", "catch", "finally", "class", "using",
            "begin", "process", "end", "in", "trap",
        ],
        Mode::Python => &[
            "def", "class", "import", "from", "return", "if", "elif", "else", "for", "while",
            "try", "except", "finally", "with", "as", "lambda", "async", "await", "yield", "raise",
            "pass", "break", "continue", "global", "nonlocal", "assert", "not", "and", "or", "is",
            "in", "None", "True", "False", "del", "match", "case",
        ],
        Mode::JavaScript | Mode::TypeScript => &[
            "const",
            "let",
            "var",
            "function",
            "return",
            "if",
            "else",
            "for",
            "while",
            "do",
            "switch",
            "case",
            "break",
            "continue",
            "class",
            "extends",
            "new",
            "delete",
            "typeof",
            "instanceof",
            "void",
            "this",
            "super",
            "try",
            "catch",
            "finally",
            "throw",
            "async",
            "await",
            "yield",
            "import",
            "export",
            "from",
            "default",
            "interface",
            "type",
            "implements",
            "enum",
            "namespace",
            "declare",
            "readonly",
            "public",
            "private",
            "protected",
            "abstract",
            "satisfies",
            "keyof",
        ],
        Mode::Json => &["true", "false", "null"],
        _ => &[],
    }
}

fn is_keyword(mode: Mode, word: &str) -> bool {
    let table = keywords(mode);
    if matches!(mode, Mode::PowerShell) {
        table.iter().any(|k| k.eq_ignore_ascii_case(word))
    } else {
        table.contains(&word)
    }
}

/// `[a.b]` sections and `key =` / `key:` names are the only unquoted keys.
fn key_line(mode: Mode, b: &[u8], at: usize, first: bool) -> bool {
    if first {
        return true;
    }
    if mode != Mode::Yaml {
        return false;
    }
    let mut k = at;
    let mut dash = false;
    while k > 0 && b[k - 1] != b'\n' {
        match b[k - 1] {
            b' ' | b'\t' => k -= 1,
            b'-' if !dash => {
                dash = true;
                k -= 1;
            }
            _ => return false,
        }
    }
    dash
}

fn key_marker(mode: Mode, b: &[u8], at: usize) -> bool {
    let j = spaces(b, at);
    match (mode, b.get(j)) {
        (Mode::Ini | Mode::Toml, Some(b'=')) => true,
        (Mode::Yaml, Some(b':')) => {
            matches!(b.get(j + 1), None | Some(b' ' | b'\t' | b'\r' | b'\n'))
        }
        _ => false,
    }
}

/// HTML/XML tags and their attributes; tag text outside `<` is untouched.
fn tag(b: &[u8], at: usize, out: &mut Vec<Span>) -> usize {
    if starts(b, at, b"<!--") {
        let end = find(b, at + 4, b"-->").map_or(b.len(), |p| p + 3);
        out.push(Span {
            start: at,
            end,
            class: Class::Comment,
        });
        return end;
    }
    if starts(b, at, b"<![CDATA[") {
        let end = find(b, at + 9, b"]]>").map_or(b.len(), |p| p + 3);
        out.push(Span {
            start: at,
            end,
            class: Class::Comment,
        });
        return end;
    }
    if starts(b, at, b"<!") {
        let end = find(b, at, b">").map_or(b.len(), |p| p + 1);
        out.push(Span {
            start: at,
            end,
            class: Class::Comment,
        });
        return end;
    }
    let mut j = at + 1;
    if b.get(j) == Some(&b'/') {
        j += 1;
    }
    if b.get(j).is_some_and(|&c| word_start(c)) {
        let end = word_end(b, j);
        out.push(Span {
            start: at,
            end,
            class: Class::Keyword,
        });
        j = end;
    } else {
        return at + 1;
    }
    while j < b.len() {
        j = spaces(b, j);
        if j >= b.len() {
            break;
        }
        match b[j] {
            b'>' => {
                j += 1;
                break;
            }
            b'/' => j += 1,
            c if word_start(c) || matches!(c, b':' | b'-' | b'.') => {
                let start = j;
                while j < b.len() && name_byte(b[j]) {
                    j += 1;
                }
                out.push(Span {
                    start,
                    end: j,
                    class: Class::Key,
                });
                let eq = spaces(b, j);
                if b.get(eq) == Some(&b'=') {
                    let mut v = spaces(b, eq + 1);
                    if let Some(&q) = b.get(v).filter(|&&c| c == b'"' || c == b'\'') {
                        let end = quoted(b, v, q, 0, true);
                        out.push(Span {
                            start: v,
                            end,
                            class: Class::Str,
                        });
                        j = end;
                    } else {
                        let start = v;
                        while v < b.len() && !b[v].is_ascii_whitespace() && !matches!(b[v], b'>') {
                            v += 1;
                        }
                        if v > start {
                            out.push(Span {
                                start,
                                end: v,
                                class: Class::Str,
                            });
                        }
                        j = v;
                    }
                }
            }
            _ => j += 1,
        }
    }
    j
}

pub(crate) fn spans(mode: Mode, text: &str) -> Vec<Span> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    if mode == Mode::Text {
        return out;
    }
    let (line_marks, marks_need_space) = match mode {
        Mode::Shell
        | Mode::PowerShell
        | Mode::Nginx
        | Mode::SshConfig
        | Mode::Toml
        | Mode::Yaml
        | Mode::Python => (&[&b"#"[..]][..], true),
        Mode::Ini => (&[&b"#"[..], &b";"[..]][..], true),
        Mode::JavaScript | Mode::TypeScript => (&[&b"//"[..]][..], false),
        _ => (&[][..], false),
    };
    let block = match mode {
        Mode::PowerShell => Some((&b"<#"[..], &b"#>"[..])),
        Mode::JavaScript | Mode::TypeScript => Some((&b"/*"[..], &b"*/"[..])),
        _ => None,
    };
    let quotes: &[u8] = match mode {
        Mode::Json | Mode::SshConfig => b"\"",
        Mode::Shell | Mode::PowerShell => b"\"'`",
        Mode::Ini | Mode::Toml | Mode::Nginx | Mode::Yaml => b"\"'",
        Mode::Python => b"\"'",
        Mode::JavaScript | Mode::TypeScript => b"\"'`",
        _ => b"",
    };
    let mut i = 0;
    let mut at_start = true;
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            at_start = true;
            i += 1;
            continue;
        }
        if at_start && matches!(c, b' ' | b'\t') {
            i += 1;
            continue;
        }
        let first = at_start;
        at_start = false;
        if matches!(mode, Mode::Html | Mode::Xml) && c == b'<' {
            i = tag(b, i, &mut out);
            continue;
        }
        if let Some((open, close)) = block
            && starts(b, i, open)
        {
            let end = find(b, i + open.len(), close).map_or(b.len(), |p| p + close.len());
            out.push(Span {
                start: i,
                end,
                class: Class::Comment,
            });
            i = end;
            continue;
        }
        if line_marks.iter().any(|mark| {
            starts(b, i, mark) && (!marks_need_space || i == 0 || b[i - 1].is_ascii_whitespace())
        }) {
            let end = line_end(b, i);
            out.push(Span {
                start: i,
                end,
                class: Class::Comment,
            });
            i = end;
            continue;
        }
        if mode == Mode::Python && (starts(b, i, b"\"\"\"") || starts(b, i, b"'''")) {
            let q = &b[i..i + 3];
            let end = find(b, i + 3, q).map_or(b.len(), |p| p + 3);
            out.push(Span {
                start: i,
                end,
                class: Class::Str,
            });
            i = end;
            continue;
        }
        if quotes.contains(&c) {
            let escape = match mode {
                Mode::Shell if c == b'\'' => 0,
                Mode::Ini | Mode::Toml | Mode::Nginx | Mode::Yaml => {
                    if c == b'"' {
                        b'\\'
                    } else {
                        0
                    }
                }
                Mode::PowerShell => b'`',
                _ => b'\\',
            };
            let multiline = matches!(mode, Mode::JavaScript | Mode::TypeScript) && c == b'`';
            let end = quoted(b, i, c, escape, multiline);
            let mut class = Class::Str;
            if mode == Mode::Json {
                let j = spaces(b, end);
                if b.get(j) == Some(&b':') {
                    class = Class::Key;
                }
            }
            out.push(Span {
                start: i,
                end,
                class,
            });
            i = end;
            continue;
        }
        if matches!(mode, Mode::Shell | Mode::PowerShell) && c == b'$' {
            let mut j = i + 1;
            if b.get(j) == Some(&b'{') {
                j = find(b, j, b"}").map_or(line_end(b, j), |p| p + 1);
            } else if b.get(j) == Some(&b'(') {
                j = find(b, j, b")").map_or(line_end(b, j), |p| p + 1);
            } else if b.get(j).is_some_and(|&c| word_start(c)) {
                j = word_end(b, j);
                while b.get(j) == Some(&b':') && b.get(j + 1).is_some_and(|&c| word_start(c)) {
                    j = word_end(b, j + 1);
                }
            }
            if j > i + 1 {
                out.push(Span {
                    start: i,
                    end: j,
                    class: Class::Var,
                });
                i = j;
                continue;
            }
            i += 1;
            continue;
        }
        if matches!(mode, Mode::Ini | Mode::Toml) && c == b'[' {
            let end = find(b, i + 1, b"]").map_or(line_end(b, i), |p| p + 1);
            out.push(Span {
                start: i,
                end,
                class: Class::Key,
            });
            i = end;
            continue;
        }
        let digit =
            c.is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_alphanumeric() && b[i - 1] != b'_');
        if digit {
            let end = number_end(b, i);
            out.push(Span {
                start: i,
                end,
                class: Class::Number,
            });
            i = end;
            continue;
        }
        if word_start(c) {
            let end = word_end(b, i);
            let word = &text[i..end];
            let class = if mode == Mode::SshConfig {
                // Match arguments can themselves be named "host". Only the
                // complete first word before whitespace or '=' is a directive.
                let directive = first
                    && b.get(end)
                        .is_none_or(|c| c.is_ascii_whitespace() || *c == b'=');
                directive.then(|| {
                    if ["Host", "Match", "Include"]
                        .iter()
                        .any(|k| word.eq_ignore_ascii_case(k))
                    {
                        Class::Keyword
                    } else {
                        Class::Key
                    }
                })
            } else if is_keyword(mode, word) || (mode == Mode::Nginx && first) {
                Some(Class::Keyword)
            } else if matches!(mode, Mode::Ini | Mode::Toml | Mode::Yaml)
                && key_line(mode, b, i, first)
                && key_marker(mode, b, end)
            {
                Some(Class::Key)
            } else {
                None
            };
            if let Some(class) = class {
                out.push(Span {
                    start: i,
                    end,
                    class,
                });
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

/// A layout job over the exact draft text: every character is appended once,
/// only its colour differs.
pub(crate) fn job(ui: &egui::Ui, mode: Mode, text: &str, wrap: f32) -> egui::text::LayoutJob {
    use egui::{
        TextFormat, TextStyle,
        text::{LayoutJob, TextWrapping},
    };
    let size = ui
        .style()
        .text_styles
        .get(&TextStyle::Monospace)
        .cloned()
        .unwrap_or_else(|| egui::FontId::monospace(12.0));
    let plain = ui.visuals().text_color();
    let dark = ui.visuals().dark_mode;
    let mut job = LayoutJob {
        wrap: TextWrapping {
            max_width: wrap,
            ..Default::default()
        },
        ..Default::default()
    };
    let format = |class: Option<Class>| TextFormat {
        font_id: size.clone(),
        color: class.map_or(plain, |c| c.color(dark)),
        ..Default::default()
    };
    let mut at = 0;
    for span in spans(mode, text) {
        if span.start > at {
            job.append(&text[at..span.start], 0.0, format(None));
        }
        job.append(&text[span.start..span.end], 0.0, format(Some(span.class)));
        at = span.end;
    }
    if at < text.len() || job.sections.is_empty() {
        job.append(&text[at..], 0.0, format(None));
    }
    job
}

/// Paint the marked lines with a background colour without touching the text:
/// the job's sections are split at line boundaries, so every character is still
/// appended exactly once and the cursor mapping stays intact.
pub(crate) fn paint_lines(
    job: &mut egui::text::LayoutJob,
    marks: &super::marks::EditMarks,
    color: egui::Color32,
) {
    use egui::text::{ByteIndex, LayoutSection};
    if marks.is_empty() || job.text.is_empty() {
        return;
    }
    // Byte offset of every line start, plus the end of the text.
    let mut starts = Vec::with_capacity(job.text.len() / 24 + 2);
    starts.push(0usize);
    for (i, b) in job.text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts.push(job.text.len());
    let end_of = |line: u32| -> usize {
        if line == 0 {
            return 0;
        }
        starts.get(line as usize).copied().unwrap_or(job.text.len())
    };
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for &(first, last) in marks.ranges() {
        let start = end_of(first.saturating_sub(1));
        let end = end_of(last).max(start);
        if start < end {
            spans.push((start, end));
        }
    }
    if spans.is_empty() {
        return;
    }
    let mut kept: Vec<LayoutSection> = Vec::with_capacity(job.sections.len() * 2);
    for section in job.sections.drain(..) {
        let (from, to) = (section.byte_range.start.0, section.byte_range.end.0);
        let mut cuts = vec![from, to];
        for &(start, end) in &spans {
            for cut in [start, end] {
                if cut > from && cut < to {
                    cuts.push(cut);
                }
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for (n, pair) in cuts.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            let mut format = section.format.clone();
            if spans.iter().any(|&(start, end)| a >= start && b <= end) {
                format.background = color;
            }
            kept.push(LayoutSection {
                leading_space: if n == 0 { section.leading_space } else { 0.0 },
                byte_range: ByteIndex(a)..ByteIndex(b),
                format,
            });
        }
    }
    job.sections = kept;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes(mode: Mode, text: &str) -> Vec<(String, Class)> {
        spans(mode, text)
            .into_iter()
            .map(|s| (text[s.start..s.end].to_string(), s.class))
            .collect()
    }
    fn has(mode: Mode, text: &str, part: &str, class: Class) -> bool {
        classes(mode, text)
            .iter()
            .any(|(slice, expected)| slice == part && *expected == class)
    }

    #[test]
    fn ssh_config_only_highlights_directives_at_line_start() {
        let text = concat!(
            "  # Host игнорируется\n",
            "\thOsT=пример\nMatch host Include\n",
            "  Include \"путь \\\"#\\\"\" # конец\n",
            "HostName узел\nPort 22\naЖЖ\n",
        );
        let mode = detect("/etc/ssh/ssh_config", text);
        assert_eq!(
            classes(mode, text),
            [
                ("# Host игнорируется", Class::Comment),
                ("hOsT", Class::Keyword),
                ("Match", Class::Keyword),
                ("Include", Class::Keyword),
                ("\"путь \\\"#\\\"\"", Class::Str),
                ("# конец", Class::Comment),
                ("HostName", Class::Key),
                ("Port", Class::Key),
                ("22", Class::Number),
            ]
            .map(|(s, class)| (s.to_owned(), class))
        );
        assert_eq!(detect("ssh_config.bak", text), Mode::Text);
        assert_eq!(detect("config", text), Mode::Text);
    }

    #[test]
    fn detection_matches_the_reference_table() {
        for (path, text, expected) in [
            ("/srv/nginx.conf", "", Mode::Nginx),
            ("/etc/nginx/sites-enabled/default", "", Mode::Nginx),
            ("/home/qa/.bashrc", "", Mode::Shell),
            ("/home/qa/.zshrc", "", Mode::Shell),
            ("/srv/run.sh", "", Mode::Shell),
            ("/srv/tool", "#!/usr/bin/env bash\n", Mode::Shell),
            ("/srv/tool", "#!/bin/sh -e\n", Mode::Shell),
            ("/edit.conf", "\u{feff}#!/bin/sh\r\n", Mode::Shell),
            ("/srv/tool", "#!/usr/bin/env python3\n", Mode::Python),
            ("/srv/tool.sh", "#!/usr/bin/env python3\n", Mode::Python),
            ("/srv/deploy.ps1", "", Mode::PowerShell),
            ("/srv/module.psm1", "", Mode::PowerShell),
            ("/srv/app.ini", "", Mode::Ini),
            ("/srv/app.properties", "", Mode::Ini),
            ("/srv/unit.service", "", Mode::Ini),
            ("/srv/unit.socket", "", Mode::Ini),
            ("/srv/Cargo.toml", "", Mode::Toml),
            ("/srv/package.json", "", Mode::Json),
            ("/srv/APP.JSON", "", Mode::Json),
            ("/srv/compose.yaml", "", Mode::Yaml),
            ("/srv/compose.yml", "", Mode::Yaml),
            ("/srv/script.py", "", Mode::Python),
            ("/srv/doc.xml", "", Mode::Xml),
            ("/srv/index.html", "", Mode::Html),
            ("/srv/page.htm", "", Mode::Html),
            ("/srv/app.js", "", Mode::JavaScript),
            ("/srv/app.mjs", "", Mode::JavaScript),
            ("/srv/app.cjs", "", Mode::JavaScript),
            ("/srv/app.ts", "", Mode::TypeScript),
            ("/srv/notes.md", "", Mode::Text),
            ("/srv/README", "", Mode::Text),
            // A shell shebang wins over the extension, python only after shell.
            ("/srv/x", "#!/bin/bash -e\n", Mode::Shell),
        ] {
            assert_eq!(detect(path, text), expected, "{path} {text:?}");
        }
    }

    #[test]
    fn every_span_is_an_ordered_char_boundary_inside_the_text() {
        let samples = [
            (
                Mode::Shell,
                "echo \"$HOME\" # note\nif [ -f x ]; then :; fi\n",
            ),
            (
                Mode::Python,
                "def f(x):\n    return \"a\"  # c\n    s = '''блок'''\n",
            ),
            (
                Mode::JavaScript,
                "const x = 1; // note\n/* блок */\nlet y = `т`;\n",
            ),
            (Mode::Json, "{\"ключ\": 1, \"b\": true, \"c\": null}\n"),
            (Mode::Yaml, "name: значение # c\n- port: 22\n"),
            (Mode::Ini, "[srv]\nport = 22\npath = \"/a\"\n"),
            (Mode::Toml, "[pkg]\nname = \"x\"\nn = 1_000\n"),
            (
                Mode::Nginx,
                "server {\n    listen 80;\n    server_name example;\n}\n",
            ),
            (Mode::Html, "<a href=\"x\">текст</a>\n<!-- c -->\n"),
            (Mode::Xml, "<?xml version=\"1.0\"?>\n<r a='1'>t</r>\n"),
            (
                Mode::PowerShell,
                "$env:PATH # x\nif ($a) { Write-Host 'я' }\n",
            ),
        ];
        for (mode, text) in samples {
            let mut last = 0;
            for span in spans(mode, text) {
                assert!(
                    text.is_char_boundary(span.start) && text.is_char_boundary(span.end),
                    "{mode:?} split a character in {text:?}"
                );
                assert!(
                    span.start >= last && span.start < span.end && span.end <= text.len(),
                    "{mode:?} produced {span:?} after {last} in {text:?}"
                );
                last = span.end;
            }
        }
    }

    #[test]
    fn comments_strings_keys_and_keywords_are_classified() {
        let shell = "if [ -f x ]; then\n    echo \"$HOME\" # note\nfi\n";
        assert!(has(Mode::Shell, shell, "if", Class::Keyword));
        assert!(has(Mode::Shell, shell, "then", Class::Keyword));
        assert!(has(Mode::Shell, shell, "\"$HOME\"", Class::Str));
        assert!(has(Mode::Shell, shell, "# note", Class::Comment));
        assert!(has(Mode::Shell, "v=$HOME\n", "$HOME", Class::Var));

        let python = "def f(x):\n    return \"a\"  # c\n    s = '''блок'''\n";
        assert!(has(Mode::Python, python, "def", Class::Keyword));
        assert!(has(Mode::Python, python, "return", Class::Keyword));
        assert!(has(Mode::Python, python, "\"a\"", Class::Str));
        assert!(has(Mode::Python, python, "'''блок'''", Class::Str));
        assert!(has(Mode::Python, python, "# c", Class::Comment));

        let json = "{\"a\": 1, \"b\": true}";
        assert!(has(Mode::Json, json, "\"a\"", Class::Key));
        assert!(has(Mode::Json, json, "1", Class::Number));
        assert!(has(Mode::Json, json, "true", Class::Keyword));

        let yaml = "name: значение # c\n- port: 22\n";
        assert!(has(Mode::Yaml, yaml, "name", Class::Key));
        assert!(has(Mode::Yaml, yaml, "port", Class::Key));
        assert!(has(Mode::Yaml, yaml, "22", Class::Number));
        assert!(has(Mode::Yaml, yaml, "# c", Class::Comment));

        let ini = "[srv]\nport = 22\npath = \"/a\"\n";
        assert!(has(Mode::Ini, ini, "[srv]", Class::Key));
        assert!(has(Mode::Ini, ini, "port", Class::Key));
        assert!(has(Mode::Ini, ini, "\"/a\"", Class::Str));
        assert!(has(Mode::Ini, ini, "22", Class::Number));

        let toml = "[pkg]\nname = \"x\"\n";
        assert!(has(Mode::Toml, toml, "[pkg]", Class::Key));
        assert!(has(Mode::Toml, toml, "name", Class::Key));
        assert!(has(Mode::Toml, toml, "\"x\"", Class::Str));

        let nginx = "server {\n    listen 80;\n}\n";
        assert!(has(Mode::Nginx, nginx, "server", Class::Keyword));
        assert!(has(Mode::Nginx, nginx, "listen", Class::Keyword));
        assert!(has(Mode::Nginx, nginx, "80", Class::Number));

        let html = "<a href=\"x\">текст</a>\n";
        assert!(has(Mode::Html, html, "<a", Class::Keyword));
        assert!(has(Mode::Html, html, "href", Class::Key));
        assert!(has(Mode::Html, html, "\"x\"", Class::Str));
        assert!(has(Mode::Html, html, "</a", Class::Keyword));
        assert!(!has(Mode::Html, html, "текст", Class::Str));

        let js = "const x = 1; // note\n/* блок */\n";
        assert!(has(Mode::JavaScript, js, "const", Class::Keyword));
        assert!(has(Mode::JavaScript, js, "1", Class::Number));
        assert!(has(Mode::JavaScript, js, "// note", Class::Comment));
        assert!(has(Mode::JavaScript, js, "/* блок */", Class::Comment));

        let ps = "$env:PATH # x\n";
        assert!(has(Mode::PowerShell, ps, "$env:PATH", Class::Var));
        assert!(has(Mode::PowerShell, ps, "# x", Class::Comment));
    }

    #[test]
    fn unterminated_or_odd_input_stops_at_a_boundary() {
        for (mode, text) in [
            (Mode::Json, "\"abc"),
            (Mode::Json, "{\"a\": \"x"),
            (Mode::JavaScript, "/* abc"),
            (Mode::JavaScript, "`abc"),
            (Mode::Python, "\"\"\"abc"),
            (Mode::Shell, "\"abc"),
            (Mode::Html, "<a href=\"x"),
            (Mode::Html, "<!-- abc"),
            (Mode::Yaml, "a: \"b"),
            (Mode::Text, "любой текст"),
            (Mode::Nginx, "#"),
        ] {
            let out = spans(mode, text);
            assert!(
                out.iter().all(|s| s.end <= text.len() && s.start < s.end),
                "{mode:?} produced an out-of-range span for {text:?}"
            );
        }
    }

    #[test]
    fn layout_keeps_every_byte_and_colours_several_classes() {
        let body = "def f(x):\n    return \"a\"  # c\n";
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| {
                let laid = job(ui, Mode::Python, body, 400.0);
                assert_eq!(laid.text, body, "highlighting must not rewrite the text");
                let colours: std::collections::BTreeSet<[u8; 4]> = laid
                    .sections
                    .iter()
                    .map(|s| s.format.color.to_array())
                    .collect();
                assert!(
                    colours.len() >= 3,
                    "expected keyword/string/comment colours, got {colours:?}"
                );
                let galley = ui.fonts_mut(|f| f.layout_job(laid));
                assert_eq!(galley.job.text, body);
                // Plain text mode paints one colour and the same characters.
                let plain = job(ui, Mode::Text, body, 400.0);
                assert_eq!(plain.text, body);
                assert_eq!(plain.sections.len(), 1);
            },
        );
    }

    #[test]
    fn marks_paint_whole_lines_and_keep_the_text() {
        let text = "aaa\nbbb\nccc\n";
        let mut job = egui::text::LayoutJob::default();
        job.append(text, 0.0, egui::TextFormat::default());
        let marks = super::super::marks::EditMarks::between(text, "aaa\nXXX\nccc\n");
        paint_lines(&mut job, &marks, egui::Color32::RED);
        assert_eq!(job.text, text);
        let painted: String = job
            .sections
            .iter()
            .filter(|s| s.format.background == egui::Color32::RED)
            .map(|s| &text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(painted, "bbb\n");
        let mut at = 0;
        for section in &job.sections {
            assert_eq!(
                section.byte_range.start.0, at,
                "sections must stay contiguous"
            );
            at = section.byte_range.end.0;
        }
        assert_eq!(at, text.len());
        // With nothing marked the sections are left exactly as they were.
        let untouched = job.sections.clone();
        paint_lines(
            &mut job,
            &super::super::marks::EditMarks::default(),
            egui::Color32::BLUE,
        );
        assert_eq!(job.sections.len(), untouched.len());
        assert!(
            job.sections
                .iter()
                .all(|s| s.format.background != egui::Color32::BLUE)
        );
    }

    #[test]
    fn marks_split_a_section_that_crosses_a_line() {
        let text = "aaa\nbbb\nccc\n";
        let mut job = egui::text::LayoutJob::default();
        // Distinct colours keep `append` from merging the two sections.
        job.append("aaa\nbb", 0.0, egui::TextFormat::default());
        job.append(
            "b\nccc\n",
            0.0,
            egui::TextFormat {
                color: egui::Color32::GREEN,
                ..Default::default()
            },
        );
        assert_eq!(job.sections.len(), 2);
        let marks = super::super::marks::EditMarks::between(text, "aaa\nXXX\nccc\n");
        paint_lines(&mut job, &marks, egui::Color32::RED);
        let painted: String = job
            .sections
            .iter()
            .filter(|s| s.format.background == egui::Color32::RED)
            .map(|s| &text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(painted, "bbb\n");
        assert_eq!(
            job.sections.len(),
            4,
            "both halves of the crossed section must be split"
        );
    }
}
