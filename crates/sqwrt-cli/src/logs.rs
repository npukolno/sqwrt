//! The log: a file a day, `$SQWRT_HOME/logs/sqwrt-YYYY-MM-DD.log`, with
//! lines like `2026-12-08T14:03:05.123Z DEBUG sqwrt_providers::pool: …`.
//!
//! Nothing is written unless asked for: `--debug` logs at `debug`, and
//! `SQWRT_LOG` (`error`, `warn`, `info`, `debug`, `trace`) at its level;
//! the more talkative of the two holds. Off, the `log` macros stop at a
//! comparison, so the crates log freely. sqwrt's own crates log at every
//! level; other crates' (rustls, hyper…) only their warnings. Files older
//! than [`KEEP_DAYS`] go at every start.
//!
//! Every line goes through [`redact`] before it is written: a secret never
//! reaches the file, whichever crate logged it.

use std::borrow::Cow;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};
use regex::{Captures, Regex};

/// Days of logs kept besides today's.
pub const KEEP_DAYS: i64 = 7;

/// What stands where a secret was.
pub const REDACTED: &str = "«redacted»";

/// Start logging into `home`'s `logs/` when `--debug` or `SQWRT_LOG` asks
/// for it, and clear out old files either way. The file written to today,
/// when there is one.
pub fn start(home: &Path, debug: bool) -> Option<PathBuf> {
    let env = std::env::var("SQWRT_LOG").ok();
    let logger = open(home, debug, env.as_deref(), SystemTime::now())?;
    let (level, path) = (logger.level, logger.path(&day(SystemTime::now())));
    log::set_logger(Box::leak(Box::new(logger))).ok()?;
    log::set_max_level(level);
    log::info!("sqwrt {} started, logging at {level}", env!("CARGO_PKG_VERSION"));
    Some(path)
}

/// Where the files go.
pub fn dir(home: &Path) -> PathBuf {
    home.join("logs")
}

/// The level `--debug` (`debug`) and `SQWRT_LOG` ask for this run; None
/// when nothing is to be written.
pub fn wanted(debug: bool) -> Option<LevelFilter> {
    level(debug, std::env::var("SQWRT_LOG").ok().as_deref())
}

/// The logger `debug` and `env` ask for, after old files are gone.
fn open(home: &Path, debug: bool, env: Option<&str>, now: SystemTime) -> Option<Logger> {
    let dir = dir(home);
    prune(&dir, now);
    let level = level(debug, env)?;
    Some(Logger { dir, level, file: Mutex::new(None) })
}

/// The level asked for; None when nothing is to be written.
fn level(debug: bool, env: Option<&str>) -> Option<LevelFilter> {
    let env = env.and_then(|e| e.trim().parse::<LevelFilter>().ok()).unwrap_or(LevelFilter::Off);
    let flag = if debug { LevelFilter::Debug } else { LevelFilter::Off };
    Some(env.max(flag)).filter(|l| *l != LevelFilter::Off)
}

struct Logger {
    dir: PathBuf,
    level: LevelFilter,
    /// The day it is open for, and the file.
    file: Mutex<Option<(String, File)>>,
}

impl Logger {
    fn path(&self, day: &str) -> PathBuf {
        self.dir.join(format!("sqwrt-{day}.log"))
    }
}

impl Log for Logger {
    fn enabled(&self, meta: &Metadata) -> bool {
        let ours = meta.target().starts_with("sqwrt");
        meta.level() <= self.level && (ours || meta.level() <= Level::Warn)
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let now = SystemTime::now();
        let message = record.args().to_string();
        // A message of several lines stays one entry: the rest indented.
        let message = redact(&message).replace("\r\n", "\n").replace('\n', "\n    ");
        let line = format!("{} {} {}: {message}\n", stamp(now), record.level(), record.target());
        let today = day(now);
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if file.as_ref().is_none_or(|(d, _)| *d != today) {
            let _ = fs::create_dir_all(&self.dir);
            *file = OpenOptions::new().create(true).append(true).open(self.path(&today)).ok().map(|f| (today, f));
        }
        if let Some((_, f)) = file.as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
    }

    fn flush(&self) {
        if let Some((_, f)) = self.file.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = f.flush();
        }
    }
}

/// Remove the logs in `dir` from more than [`KEEP_DAYS`] days before `now`.
fn prune(dir: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let today = days(now);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(date) = name.to_str().and_then(|n| n.strip_prefix("sqwrt-")?.strip_suffix(".log")) else { continue };
        if parse_day(date).is_some_and(|d| today - d > KEEP_DAYS) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether a header, a field, a parameter or an option by this name holds
/// a secret.
fn sensitive(name: &str) -> bool {
    let name = name.trim_start_matches('-').to_ascii_lowercase();
    ["key", "token", "secret", "auth", "cookie", "password", "passwd", "credential", "verifier", "signature"]
        .iter()
        .any(|w| name.contains(w))
}

/// `text` without the secrets in it, each replaced by [`REDACTED`]:
///
/// - the values of JSON string fields named like a secret (`api_key`,
///   `access_token`, `refresh_token`, `id_token`, `password`,
///   `client_secret`, …: [`sensitive`]);
/// - the values of headers so named (`Authorization`, `x-api-key`,
///   `Cookie`, anything with `key`, `token`, `secret` or `auth`), one to
///   a line as `Name: value`;
/// - query and form parameters (`?key=…`, `&access_token=…`) and command
///   options (`--api-key …`, `--token=…`) so named;
/// - what follows `Bearer` or `Basic`;
/// - whatever has the shape of a key sqwrt knows (`sk-ant-…`, `ghp_…`,
///   private keys: [`sqwrt_core::secret_spans`]).
pub fn redact(text: &str) -> Cow<'_, str> {
    static RULES: OnceLock<[Regex; 5]> = OnceLock::new();
    let [field, header, param, option, scheme] = RULES.get_or_init(|| {
        [
            Regex::new(r#""([^"\\]{1,64})"(\s*:\s*)"(?:[^"\\]|\\.)*""#),
            Regex::new(r"(?m)^(\s*)([A-Za-z0-9_-]{1,64})(\s*:[ \t]*)(\S.*?)\s*$"),
            Regex::new(r"(^|[?&\s])([A-Za-z0-9_.\[\]-]{1,64})=([^&\s\x22'`)\]},;]+)"),
            Regex::new(r"(^|\s)(--?[A-Za-z0-9_-]{1,64})(\s+)([^\s-]\S*)"),
            Regex::new(r"(?i)\b(bearer|basic)(\s+)[A-Za-z0-9._~+/=-]+"),
        ]
        .map(|r| r.expect("a valid rule"))
    });
    let mut out = Cow::Borrowed(text);
    let mut apply = |rule: &Regex, with: &dyn Fn(&Captures) -> String| {
        if let Cow::Owned(s) = rule.replace_all(&out, |c: &Captures| with(c)) {
            out = Cow::Owned(s);
        }
    };
    apply(field, &|c| if sensitive(&c[1]) { format!("\"{}\"{}\"{REDACTED}\"", &c[1], &c[2]) } else { c[0].to_owned() });
    apply(header, &|c| if sensitive(&c[2]) { format!("{}{}{}{REDACTED}", &c[1], &c[2], &c[3]) } else { c[0].to_owned() });
    apply(param, &|c| if sensitive(&c[2]) { format!("{}{}={REDACTED}", &c[1], &c[2]) } else { c[0].to_owned() });
    apply(option, &|c| if sensitive(&c[2]) { format!("{}{}{}{REDACTED}", &c[1], &c[2], &c[3]) } else { c[0].to_owned() });
    apply(scheme, &|c| format!("{}{}{REDACTED}", &c[1], &c[2]));
    let spans = sqwrt_core::secret_spans(&out);
    if spans.is_empty() {
        return out;
    }
    let mut cleaned = String::with_capacity(out.len());
    let mut at = 0;
    for span in spans {
        cleaned.push_str(&out[at..span.start]);
        cleaned.push_str(REDACTED);
        at = span.end;
    }
    cleaned.push_str(&out[at..]);
    Cow::Owned(cleaned)
}

/// Days since 1970-01-01 (UTC).
fn days(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64 / 86400)
}

/// The calendar date of a day since 1970 (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Days since 1970 of a calendar date, the inverse of [`civil`].
fn from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `2026-12-08`, the day `t` is in, UTC.
fn day(t: SystemTime) -> String {
    let (y, m, d) = civil(days(t));
    format!("{y:04}-{m:02}-{d:02}")
}

/// The day a `YYYY-MM-DD` names, since 1970.
fn parse_day(s: &str) -> Option<i64> {
    let mut parts = s.split('-');
    let (y, m, d) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    (parts.next().is_none() && (1..=12).contains(&m) && (1..=31).contains(&d)).then(|| from_civil(y, m, d))
}

/// `2026-12-08T14:03:05.123Z`.
fn stamp(t: SystemTime) -> String {
    let since = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs() % 86400;
    format!("{}T{:02}:{:02}:{:02}.{:03}Z", day(t), secs / 3600, secs / 60 % 60, secs % 60, since.subsec_millis())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn secrets_never_reach_the_log() {
        let gh = format!("ghp_{}", "a1".repeat(18));
        let table: &[(&str, &str)] = &[
            // Headers, one to a line.
            ("Authorization: Bearer abc.def", "Authorization: «redacted»"),
            ("  x-api-key: sk-test-123", "  x-api-key: «redacted»"),
            ("cookie: session=1; other=2", "cookie: «redacted»"),
            ("x-goog-api-key: AIza0", "x-goog-api-key: «redacted»"),
            ("anthropic-version: 2023-06-01", "anthropic-version: 2023-06-01"),
            ("content-type: application/json", "content-type: application/json"),
            // JSON fields.
            (r#"{"api_key":"k1","model":"m"}"#, r#"{"api_key":"«redacted»","model":"m"}"#),
            (r#"{"access_token": "a\"b", "refresh_token":"r", "id_token":"i"}"#, r#"{"access_token": "«redacted»", "refresh_token":"«redacted»", "id_token":"«redacted»"}"#),
            (r#"{"password":"p","client_secret":"s","max_tokens":100}"#, r#"{"password":"«redacted»","client_secret":"«redacted»","max_tokens":100}"#),
            (r#"{"headers":{"Authorization":"Bearer x"}}"#, r#"{"headers":{"Authorization":"«redacted»"}}"#),
            // Query and form parameters, command options.
            ("GET https://x.io/v1/models?key=AI123&alt=sse", "GET https://x.io/v1/models?key=«redacted»&alt=sse"),
            ("POST /token grant_type=refresh_token&refresh_token=r1&client_id=c", "POST /token grant_type=refresh_token&refresh_token=«redacted»&client_id=c"),
            ("https://x.io/cb?code=1&access_token=t", "https://x.io/cb?code=1&access_token=«redacted»"),
            ("starting `server --api-key abc --port 3`", "starting `server --api-key «redacted» --port 3`"),
            ("starting `server --token=abc`", "starting `server --token=«redacted»`"),
            // Schemes and shapes, wherever they are.
            ("refused (Bearer eyJhbGciOi.x.y)", "refused (Bearer «redacted»)"),
            ("said: sk-ant-api03-0123456789abcdefghijklmnopqrstuv", "said: «redacted»"),
            ("-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----", "«redacted»"),
            // What holds nothing stays as it was.
            ("POST https://api.openai.com/v1/chat/completions · model gpt-5", "POST https://api.openai.com/v1/chat/completions · model gpt-5"),
            ("429 in 120 ms", "429 in 120 ms"),
        ];
        for (text, said) in table {
            assert_eq!(redact(text), *said, "{text}");
        }
        assert_eq!(redact(&format!("echo {gh}")), "echo «redacted»");
        assert!(matches!(redact("nothing here"), Cow::Borrowed(_)), "no copy when nothing is cut");
    }

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sqwrt-logs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_log_is_written_only_when_asked_for() {
        let home = dir("asked");
        let now = SystemTime::now();
        assert!(open(&home, false, None, now).is_none());
        assert!(open(&home, false, Some("off"), now).is_none());
        assert!(open(&home, false, Some("nonsense"), now).is_none());
        assert!(!home.join("logs").exists(), "nothing written");
        assert_eq!(level(true, None), Some(LevelFilter::Debug));
        assert_eq!(level(true, Some("trace")), Some(LevelFilter::Trace), "the more talkative holds");
        assert_eq!(level(true, Some("warn")), Some(LevelFilter::Debug));
        assert_eq!(level(false, Some("INFO")), Some(LevelFilter::Info));

        let logger = open(&home, true, None, now).unwrap();
        let say = |level: Level, target: &str, text: &str| {
            logger.log(&Record::builder().args(format_args!("{text}")).level(level).target(target).build());
        };
        say(Level::Debug, "sqwrt_providers::pool", "POST https://x.io/v1/chat/completions\nAuthorization: Bearer k");
        say(Level::Trace, "sqwrt_providers", "a body");
        say(Level::Debug, "rustls::client", "someone else's chatter");
        say(Level::Warn, "rustls::client", "someone else's warning");
        logger.flush();
        let file = home.join("logs").join(format!("sqwrt-{}.log", day(now)));
        let written = fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = written.lines().collect();
        let _ = fs::remove_dir_all(&home);
        assert_eq!(lines.len(), 3, "{written}");
        let (stamp, rest) = lines[0].split_once(' ').unwrap();
        assert!(stamp.len() == 24 && stamp.ends_with('Z') && stamp.as_bytes()[10] == b'T', "{stamp}");
        assert_eq!(rest, "DEBUG sqwrt_providers::pool: POST https://x.io/v1/chat/completions");
        assert_eq!(lines[1], "    Authorization: «redacted»", "a second line, indented and redacted");
        assert!(lines[2].ends_with("WARN rustls::client: someone else's warning"), "{written}");
    }

    #[test]
    fn logs_older_than_a_week_are_removed() {
        let home = dir("old");
        let logs = home.join("logs");
        fs::create_dir_all(&logs).unwrap();
        let now = SystemTime::now();
        let ago = |d: u64| day(now - Duration::from_secs(d * 86400));
        for name in [ago(0), ago(7), ago(8), ago(400)].map(|d| format!("sqwrt-{d}.log")).into_iter().chain(["notes.txt".to_owned(), "sqwrt-junk.log".to_owned()]) {
            fs::write(logs.join(name), "x").unwrap();
        }
        // Off as well: old files go at every start.
        assert!(open(&home, false, None, now).is_none());
        let mut left: Vec<String> = fs::read_dir(&logs).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        left.sort();
        let _ = fs::remove_dir_all(&home);
        let mut kept = vec![format!("sqwrt-{}.log", ago(0)), format!("sqwrt-{}.log", ago(7)), "notes.txt".into(), "sqwrt-junk.log".into()];
        kept.sort();
        assert_eq!(left, kept);
    }

    #[test]
    fn days_and_stamps() {
        assert_eq!(day(UNIX_EPOCH), "1970-01-01");
        let t = UNIX_EPOCH + Duration::from_millis(1_796_738_585_123);
        assert_eq!(stamp(t), "2026-12-08T14:03:05.123Z");
        assert_eq!(parse_day("2026-12-08"), Some(days(t)));
        assert_eq!(parse_day("2024-02-29").map(civil), Some((2024, 2, 29)));
        assert_eq!(parse_day("2026-13-01"), None);
    }
}
