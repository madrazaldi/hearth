//! Writes a buffer's local log to a file the user can read or process:
//! plain text, one line per message, or the messages as a JSON array.

use crate::irc::message::Message;
use crate::irc::time::{format_ms, now_ms, parse_ms};
use crate::store::{strip_formatting, Db};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Text,
    Json,
}

impl ExportFormat {
    fn extension(self) -> &'static str {
        match self {
            ExportFormat::Text => "txt",
            ExportFormat::Json => "json",
        }
    }
}

/// How many messages are read from the log at a time.
const PAGE: usize = 1000;

/// A file name made of `name`, safe on every platform.
fn file_stem(name: &str) -> String {
    let clean: String = name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '#' | '-' | '_' | '.' | '+') { c } else { '_' }).collect();
    let clean = clean.trim_matches(|c| c == '.' || c == '_').to_string();
    if clean.is_empty() {
        "log".into()
    } else {
        clean.chars().take(80).collect()
    }
}

/// Where an export goes and in which format.
///
/// Without `chosen` it is a new file in `default_dir`, named after the buffer
/// and the day. A chosen path is taken as given (`~/` is the home directory,
/// a relative path is under `default_dir`); a directory gets the default
/// name. The format is `format`, or what the chosen file's extension says.
pub fn destination(default_dir: &Path, home: Option<&Path>, name: &str, format: Option<ExportFormat>, chosen: Option<&str>) -> (PathBuf, ExportFormat) {
    let chosen = chosen.map(str::trim).filter(|c| !c.is_empty());
    let named = |dir: &Path, format: ExportFormat| {
        let day = &format_ms(now_ms())[..10];
        let stem = format!("{}-{day}", file_stem(name));
        // Never over an earlier export of the same day.
        (1..)
            .map(|n| dir.join(if n == 1 { format!("{stem}.{}", format.extension()) } else { format!("{stem}-{n}.{}", format.extension()) }))
            .find(|p| !p.exists())
            .unwrap()
    };
    let Some(chosen) = chosen else {
        let format = format.unwrap_or(ExportFormat::Text);
        return (named(default_dir, format), format);
    };
    let path = match (chosen.strip_prefix("~/").or_else(|| chosen.strip_prefix("~\\")), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if chosen == "~" => home.map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(chosen)),
        _ => PathBuf::from(chosen),
    };
    let path = if path.is_absolute() { path } else { default_dir.join(path) };
    if path.is_dir() || chosen.ends_with(['/', '\\']) {
        let format = format.unwrap_or(ExportFormat::Text);
        return (named(&path, format), format);
    }
    let by_extension = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) { ExportFormat::Json } else { ExportFormat::Text };
    (path.clone(), format.unwrap_or(by_extension))
}

/// Write everything logged for `target` on `network` to `path`, which must
/// not exist yet. `title` heads a text export. Returns how many messages
/// were written; none at all is an error and leaves no file.
pub fn export(db: &Db, network: &str, target: &str, title: &str, path: &Path, format: ExportFormat) -> Result<usize> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    // Conversations: for their owner to read, like the log they come from.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => anyhow!("{} already exists", path.display()),
        _ => anyhow!("could not create {}: {e}", path.display()),
    })?;
    let written = write_all(db, network, target, title, std::io::BufWriter::new(file), format);
    match written {
        Ok(n) if n > 0 => Ok(n),
        other => {
            let _ = std::fs::remove_file(path);
            other.and(Err(anyhow!("no messages are saved on this computer for this buffer")))
        }
    }
}

fn write_all(db: &Db, network: &str, target: &str, title: &str, mut out: impl Write, format: ExportFormat) -> Result<usize> {
    let mut count = 0;
    let mut after = None;
    match format {
        ExportFormat::Text => writeln!(out, "# {title} (exported by Hearth; times are UTC)")?,
        ExportFormat::Json => out.write_all(b"[")?,
    }
    loop {
        let page = db.page(network, target, after, PAGE)?;
        for (_, _, msg) in &page {
            match format {
                ExportFormat::Text => writeln!(out, "{}", text_line(msg))?,
                ExportFormat::Json => {
                    out.write_all(if count == 0 { b"\n  " } else { b",\n  " })?;
                    serde_json::to_writer(&mut out, msg)?;
                }
            }
            count += 1;
        }
        match page.last() {
            Some((time, id, _)) if page.len() == PAGE => after = Some((*time, *id)),
            _ => break,
        }
    }
    if format == ExportFormat::Json {
        out.write_all(b"\n]\n")?;
    }
    out.flush()?;
    Ok(count)
}

/// One message as a line of a text log.
fn text_line(m: &Message) -> String {
    let stamp = m.tag("time").and_then(parse_ms).map(format_ms).map(|t| format!("{} {}", &t[..10], &t[11..19])).unwrap_or_default();
    let nick = m.source.as_ref().map_or("*", |s| s.nick.as_str());
    let last = strip_formatting(m.params.last().map(String::as_str).unwrap_or(""));
    let reason = |text: &str| if text.is_empty() { String::new() } else { format!(" ({text})") };
    let body = match m.command.as_str() {
        "PRIVMSG" => match m.param(1).strip_prefix("\x01ACTION ") {
            Some(action) => format!("* {nick} {}", strip_formatting(action.trim_end_matches('\x01'))),
            None => format!("<{nick}> {last}"),
        },
        "NOTICE" => format!("-{nick}- {last}"),
        "JOIN" => format!("--> {nick} joined"),
        "PART" => format!("<-- {nick} left{}", reason(if m.params.len() > 1 { &last } else { "" })),
        "QUIT" => format!("<-- {nick} quit{}", reason(&last)),
        "KICK" => format!("<-- {} was kicked by {nick}{}", m.param(1), reason(if m.params.len() > 2 { &last } else { "" })),
        "NICK" => format!("--- {nick} is now known as {}", m.param(0)),
        "TOPIC" => format!("--- {nick} changed the topic to: {last}"),
        "MODE" => format!("--- {nick} set mode {}", m.params.get(1..).unwrap_or_default().join(" ")),
        other => format!("--- {nick} {other} {}", m.params.join(" ")).trim_end().to_string(),
    };
    // A message is one line, whatever it contains.
    format!("[{stamp}] {body}").replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::LogEntry;
    use crate::test_util::TempDir;

    fn log(db: &Db, raw: &str) {
        db.log(LogEntry { network: "srv".into(), target: "#a".into(), msg: Message::parse(raw).unwrap() });
    }

    fn sample() -> Db {
        let db = Db::memory().unwrap();
        log(&db, "@time=2026-01-01T10:00:00.000Z :ann!u@h JOIN #a");
        log(&db, "@time=2026-01-01T10:00:01.500Z;msgid=m1 :ann!u@h PRIVMSG #a :hello \x02world\x02");
        log(&db, "@time=2026-01-01T10:00:02.000Z :bob!u@h PRIVMSG #a :\x01ACTION waves\x01");
        log(&db, "@time=2026-01-01T10:00:03.000Z :srv NOTICE #a :be nice");
        log(&db, "@time=2026-01-01T10:00:04.000Z :ann!u@h TOPIC #a :New topic");
        log(&db, "@time=2026-01-01T10:00:05.000Z :ann!u@h KICK #a bob :enough");
        log(&db, "@time=2026-01-01T10:00:06.000Z :ann!u@h MODE #a +o cat");
        log(&db, "@time=2026-01-01T10:00:07.000Z :cat!u@h PART #a");
        log(&db, "@time=2026-01-01T10:00:08.000Z :ann!u@h QUIT :gone\nfishing");
        // Another buffer's lines stay out.
        db.log(LogEntry {
            network: "srv".into(),
            target: "#b".into(),
            msg: Message::parse("@time=2026-01-01T10:00:09.000Z :ann!u@h PRIVMSG #b :elsewhere").unwrap(),
        });
        db
    }

    #[test]
    fn a_text_export_is_one_readable_line_per_message_oldest_first() {
        let dir = TempDir::new();
        let path = dir.path().join("out").join("a.txt");
        assert_eq!(export(&sample(), "srv", "#a", "#a on Libera", &path, ExportFormat::Text).unwrap(), 9);
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            [
                "# #a on Libera (exported by Hearth; times are UTC)",
                "[2026-01-01 10:00:00] --> ann joined",
                "[2026-01-01 10:00:01] <ann> hello world",
                "[2026-01-01 10:00:02] * bob waves",
                "[2026-01-01 10:00:03] -srv- be nice",
                "[2026-01-01 10:00:04] --- ann changed the topic to: New topic",
                "[2026-01-01 10:00:05] <-- bob was kicked by ann (enough)",
                "[2026-01-01 10:00:06] --- ann set mode +o cat",
                "[2026-01-01 10:00:07] <-- cat left",
                "[2026-01-01 10:00:08] <-- ann quit (gone fishing)",
            ]
        );
    }

    #[test]
    fn a_json_export_is_an_array_of_the_messages_as_logged() {
        let dir = TempDir::new();
        let path = dir.path().join("a.json");
        let db = sample();
        assert_eq!(export(&db, "srv", "#a", "", &path, ExportFormat::Json).unwrap(), 9);
        let back: Vec<Message> = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back.len(), 9);
        assert_eq!(back[1].tag("msgid"), Some("m1"));
        assert_eq!(back[1].param(1), "hello \x02world\x02", "formatting is kept for programs");
        assert_eq!(serde_json::to_string(&back).unwrap(), serde_json::to_string(&db.history("srv", "#a", None, 100).unwrap()).unwrap());
    }

    #[test]
    fn a_long_log_is_exported_whole_across_pages_even_when_times_repeat() {
        let db = Db::memory().unwrap();
        for i in 0..PAGE * 2 + 7 {
            // Many lines share a millisecond, also at the page boundaries.
            log(&db, &format!("@time=2026-01-01T10:00:0{}.000Z :ann!u@h PRIVMSG #a :line {i}", i / 700));
        }
        let dir = TempDir::new();
        let path = dir.path().join("a.txt");
        assert_eq!(export(&db, "srv", "#a", "t", &path, ExportFormat::Text).unwrap(), PAGE * 2 + 7);
        let text = std::fs::read_to_string(&path).unwrap();
        let numbers: Vec<usize> = text.lines().skip(1).map(|l| l.rsplit(' ').next().unwrap().parse().unwrap()).collect();
        assert_eq!(numbers, (0..PAGE * 2 + 7).collect::<Vec<_>>());
    }

    #[test]
    fn nothing_is_overwritten_and_an_empty_export_leaves_no_file() {
        let dir = TempDir::new();
        let db = sample();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "mine").unwrap();
        let err = export(&db, "srv", "#a", "t", &path, ExportFormat::Text).unwrap_err();
        assert!(err.to_string().ends_with("already exists"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");

        let empty = dir.path().join("empty.json");
        let err = export(&db, "srv", "#nowhere", "t", &empty, ExportFormat::Json).unwrap_err();
        assert!(err.to_string().contains("no messages are saved"), "{err}");
        assert!(!empty.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_export_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let path = dir.path().join("a.txt");
        export(&sample(), "srv", "#a", "t", &path, ExportFormat::Text).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn the_destination_defaults_to_a_new_dated_file_and_honours_a_chosen_one() {
        let dir = TempDir::new();
        let (d, home) = (dir.path(), dir.path().join("home"));
        std::fs::create_dir_all(home.join("logs")).unwrap();
        let day = &format_ms(now_ms())[..10];
        let to = |format, chosen: Option<&str>| destination(d, Some(&home), "Libera: #rust/dev", format, chosen);

        let (first, format) = to(None, None);
        assert_eq!((first.clone(), format), (d.join(format!("Libera__#rust_dev-{day}.txt")), ExportFormat::Text));
        std::fs::write(&first, "").unwrap();
        assert_eq!(to(None, None).0, d.join(format!("Libera__#rust_dev-{day}-2.txt")), "an earlier export is kept");
        assert_eq!(to(Some(ExportFormat::Json), Some("  ")).0, d.join(format!("Libera__#rust_dev-{day}.json")));

        // A chosen file: as given, the extension deciding the format unless one was asked for.
        let abs = d.join("mine.JSON");
        assert_eq!(to(None, Some(abs.to_str().unwrap())), (abs.clone(), ExportFormat::Json));
        assert_eq!(to(Some(ExportFormat::Text), Some(abs.to_str().unwrap())), (abs, ExportFormat::Text));
        assert_eq!(to(None, Some("~/logs/rust.log")), (home.join("logs").join("rust.log"), ExportFormat::Text));
        assert_eq!(to(None, Some("notes/rust.txt")).0, d.join("notes").join("rust.txt"), "relative to the default folder");
        // A chosen folder gets the default name.
        assert_eq!(to(None, Some("~/logs")).0, home.join("logs").join(format!("Libera__#rust_dev-{day}.txt")));
        assert_eq!(to(Some(ExportFormat::Json), Some("~/new/")).0, home.join("new").join(format!("Libera__#rust_dev-{day}.json")));

        assert_eq!(file_stem("../../etc/passwd"), "etc_passwd");
        assert_eq!(file_stem("///"), "log");
        assert_eq!(file_stem("ünï#chan"), "ünï#chan");
    }
}
