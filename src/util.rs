//! Small helpers: paths, processes, number formatting.

use anyhow::{Context, Result, anyhow};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

pub fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `std::env::join_paths` for PYTHONPATH, DOTNET_STARTUP_HOOKS and the like, but an entry holding the
/// separator (`:` on Unix, `;` on Windows, where join_paths would quote it and Python wouldn't unquote it)
/// is an error that names it.
pub fn join_search_path(paths: impl IntoIterator<Item = PathBuf>) -> Result<OsString> {
    let paths: Vec<PathBuf> = paths.into_iter().collect();
    let sep = if cfg!(windows) { ';' } else { ':' };
    for p in &paths {
        let s = p.to_string_lossy();
        if let Some(c) = s.chars().find(|&c| c == sep || (cfg!(windows) && c == '"')) {
            return Err(anyhow!("`{s}` can't go on a search path: it contains `{c}`"));
        }
    }
    Ok(std::env::join_paths(&paths)?)
}

/// Path from directory from to to, both absolute.
pub fn relative(from: &Path, to: &Path) -> PathBuf {
    let a: Vec<Component> = from.components().collect();
    let b: Vec<Component> = to.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut out = PathBuf::new();
    for _ in common..a.len() {
        out.push("..");
    }
    for c in &b[common..] {
        out.push(c);
    }
    out
}

/// "python3" from "python3", "/usr/bin/python3" or "C:\\Python\\python.exe", on any OS.
pub fn program_stem(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program).to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

pub fn forward_slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// A name safe for Rust crates and Python modules.
pub fn slug(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect()
}

/// Eight hex digits that follow `text` exactly (FNV-1a, folded to 32 bits). `slug` folds case and punctuation
/// together, so names made from it alone can collide: this tells the originals apart.
pub fn tag(text: &str) -> String {
    let h = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{:08x}", (h ^ (h >> 32)) & 0xffff_ffff)
}

/// Strict and reserved Rust 2024 keywords that are valid after `r#`.
const RAWABLE_KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "do", "dyn", "else", "enum",
    "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "macro", "match", "mod", "move",
    "mut", "override", "priv", "pub", "ref", "return", "static", "struct", "trait", "true", "try", "type", "typeof",
    "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

/// Escape a sanitized ASCII identifier so it is a valid Rust 2024 identifier.
/// `crate`, `self`, `super`, and `Self` cannot be raw identifiers (`r#...`), so they take a trailing `_`.
pub fn rust_ident(s: &str) -> String {
    if s.is_empty() {
        "_arg".into()
    } else if s == "_" {
        "__".into()
    } else if s.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{s}")
    } else if matches!(s, "crate" | "self" | "super" | "Self") {
        format!("{s}_")
    } else if RAWABLE_KEYWORDS.contains(&s) {
        format!("r#{s}")
    } else {
        s.to_string()
    }
}

/// Non-blank lines in a file, 0 if it can't be read.
pub fn count_lines(path: &Path) -> usize {
    std::fs::read_to_string(path).map(|t| t.lines().filter(|l| !l.trim().is_empty()).count()).unwrap_or(0)
}

pub fn output(cmd: &mut Command, what: &str) -> Result<Output> {
    cmd.output().with_context(|| format!("couldn't start {what} ({})", cmd.get_program().to_string_lossy()))
}

/// Like [`output`], but stops the command once `limit` has passed: asks it to close first (WM_CLOSE on Windows,
/// SIGTERM elsewhere), so it can shut down cleanly and write what it has, then ends it for good after `grace`.
/// Also says whether it had to be stopped.
pub fn output_for(cmd: &mut Command, what: &str, limit: Option<Duration>, grace: Duration) -> Result<(Output, bool)> {
    output_signalling(cmd, what, limit, grace, "TERM")
}

/// output_for, asking the process to stop with this signal on Unix (INT is Ctrl+C).
pub fn output_signalling(
    cmd: &mut Command,
    what: &str,
    limit: Option<Duration>,
    grace: Duration,
    signal: &str,
) -> Result<(Output, bool)> {
    output_stopping(cmd, what, limit, grace, signal, || true)
}

/// output_signalling, for an app that saves its own results on time: where it can't be asked to close (a
/// console app on Windows), it's left to run, at most `grace` longer, until `saved` says they're written.
pub fn output_stopping(
    cmd: &mut Command,
    what: &str,
    limit: Option<Duration>,
    grace: Duration,
    signal: &str,
    saved: impl Fn() -> bool,
) -> Result<(Output, bool)> {
    let Some(limit) = limit else { return Ok((output(cmd, what)?, false)) };
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("couldn't start {what} ({})", cmd.get_program().to_string_lossy()))?;
    /// Copies what `r` yields into `sink` as it arrives, so a reader still blocked later has left what it got.
    fn drain<R: Read + Send + 'static>(r: Option<R>, sink: Arc<Mutex<Vec<u8>>>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let Some(mut r) = r else { return };
            let mut chunk = [0u8; 8192];
            loop {
                match r.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => sink.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        })
    }
    let (out_buf, err_buf) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let readers = [drain(child.stdout.take(), out_buf.clone()), drain(child.stderr.take(), err_buf.clone())];
    let started = Instant::now();
    let mut asked: Option<(Instant, bool)> = None;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        match asked {
            None if started.elapsed() >= limit => asked = Some((Instant::now(), ask_to_close(child.id(), signal))),
            Some((at, closing)) if at.elapsed() >= grace || (!closing && saved()) => {
                let _ = child.kill();
                break child.wait()?;
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // A grandchild that inherited the pipes keeps them open after the app is gone, and its output isn't the app's:
    // wait a moment for the rest of what the app wrote, then take what there is and let the readers go.
    let until = Instant::now() + PIPE_GRACE;
    while readers.iter().any(|r| !r.is_finished()) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    let take = |buf: &Mutex<Vec<u8>>| std::mem::take(&mut *buf.lock().unwrap_or_else(PoisonError::into_inner));
    let out = Output { status, stdout: take(&out_buf), stderr: take(&err_buf) };
    Ok((out, asked.is_some()))
}

/// How long output_stopping waits for the pipes to close once the app has ended.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// Ask a process to close the way a user would. False if it can't be asked (a console app on Windows).
fn ask_to_close(pid: u32, signal: &str) -> bool {
    let flag = format!("-{signal}");
    let (program, args) = if cfg!(windows) { ("taskkill", ["/PID"]) } else { ("kill", [flag.as_str()]) };
    Command::new(program)
        .args(args)
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn combined(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

pub fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

pub fn secs(s: f64) -> String {
    if s >= 1.0 {
        format!("{s:.2}s")
    } else if s >= 1e-3 {
        format!("{:.0}ms", s * 1e3)
    } else {
        format!("{:.0}µs", s * 1e6)
    }
}

pub fn nanos(ns: f64) -> String {
    if ns < 1e3 {
        format!("{ns:.0}ns")
    } else if ns < 1e6 {
        format!("{:.1}µs", ns / 1e3)
    } else {
        format!("{:.1}ms", ns / 1e6)
    }
}

pub fn times(x: f64) -> String {
    if x >= 10.0 { format!("{x:.0}×") } else { format!("{x:.1}×") }
}

pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Year, month and day of a day counted from 1970-01-01 (proleptic Gregorian calendar).
pub fn civil_date(days: i64) -> (i64, u32, u32) {
    // years run March to February here, so the leap day comes last
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    (yoe + era * 400 + i64::from(month <= 2), month as u32, day as u32)
}

/// Today's date in UTC, e.g. "2026-11-26"; None if the clock is before 1970.
pub fn today() -> Option<String> {
    now_utc().map(|t| t[..10].to_string())
}

/// The time in UTC, e.g. "2026-11-26T18:40:00Z"; None if the clock is before 1970.
pub fn now_utc() -> Option<String> {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(utc(secs))
}

fn utc(secs: u64) -> String {
    let (y, m, d) = civil_date((secs / 86_400) as i64);
    let t = secs % 86_400;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", t / 3600, t / 60 % 60, t % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_path_entry_with_the_separator_is_named_in_the_error() {
        let sep = if cfg!(windows) { ';' } else { ':' };
        let ok = join_search_path([PathBuf::from("a"), PathBuf::from("b")]).unwrap();
        assert_eq!(std::env::split_paths(&ok).count(), 2);
        let err = join_search_path([PathBuf::from("a"), PathBuf::from(format!("x{sep}y"))]).unwrap_err().to_string();
        assert!(err.contains(&format!("x{sep}y")) && err.contains("can't go on a search path"), "{err}");
    }

    #[test]
    fn a_grandchild_holding_the_pipes_does_not_hold_up_the_result() {
        // the app prints and exits, but leaves a process behind that inherited its stdout and stderr
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo hi & start /B ping -n 20 127.0.0.1 > nul"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "echo hi; sleep 20 &"]);
            c
        };
        let started = Instant::now();
        let (out, stopped) = output_stopping(
            &mut cmd,
            "the test app",
            Some(Duration::from_secs(60)),
            Duration::from_secs(1),
            "TERM",
            || true,
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(15), "waited for the grandchild: {:?}", started.elapsed());
        assert!(!stopped && out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("hi"), "{:?}", out.stdout);
    }

    #[test]
    fn output_stopping_keeps_everything_a_finished_app_wrote() {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo out & echo err 1>&2"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "echo out; echo err >&2"]);
            c
        };
        let (out, stopped) = output_stopping(
            &mut cmd,
            "the test app",
            Some(Duration::from_secs(60)),
            Duration::from_secs(1),
            "TERM",
            || true,
        )
        .unwrap();
        assert!(!stopped);
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("out"), "{:?}", out.stdout);
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("err"), "{:?}", out.stderr);
    }

    #[test]
    fn tags_tell_apart_what_slugs_fold_together() {
        assert_eq!(tag("app.py:work"), tag("app.py:work"));
        assert_eq!(tag("app.py:work").len(), 8);
        assert!(tag("x").bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        for (a, b) in [("app.py:work", "app.py:Work"), ("a_b.f", "a.b_f"), ("Parse", "parse"), ("m.f-1", "m.f_1")] {
            assert_eq!(slug(a), slug(b), "{a} and {b} slug alike");
            assert_ne!(tag(a), tag(b), "{a} and {b}");
        }
    }

    #[test]
    fn relative_paths() {
        let r = relative(Path::new("/a/b/c"), Path::new("/a/.fast/lib"));
        assert_eq!(forward_slashes(&r), "../../.fast/lib");
        assert_eq!(forward_slashes(&relative(Path::new("/a"), Path::new("/a/x"))), "x");
    }

    #[test]
    fn formatting() {
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(12), "12");
        assert_eq!(times(87.4), "87×");
        assert_eq!(times(3.21), "3.2×");
        assert_eq!(slug("text.utils.Lev-1"), "text_utils_lev_1");
        assert_eq!(nanos(350.0), "350ns");
        assert_eq!(secs(0.25), "250ms");
    }

    #[test]
    fn days_since_1970_become_dates() {
        assert_eq!(civil_date(0), (1970, 1, 1));
        assert_eq!(civil_date(10_956), (1999, 12, 31));
        assert_eq!(civil_date(11_016), (2000, 2, 29), "a leap day in a year divisible by 400");
        assert_eq!(civil_date(19_782), (2024, 2, 29));
        assert_eq!(civil_date(19_783), (2024, 3, 1));
        assert_eq!(civil_date(20_783), (2026, 11, 26));
        assert_eq!((civil_date(47_540), civil_date(47_541)), ((2100, 2, 28), (2100, 3, 1)), "2100 has no leap day");
        assert_eq!(civil_date(-1), (1969, 12, 31));
        let today = today().unwrap();
        assert!(today.len() == 10 && today.starts_with("20"), "{today}");
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(20_783 * 86_400 + 18 * 3600 + 40 * 60 + 5), "2026-11-26T18:40:05Z");
        assert!(now_utc().unwrap().starts_with(&today));
    }

    #[test]
    fn rust_ident_compiles_for_all_rust_2024_keywords() {
        assert_eq!(rust_ident("crate"), "crate_");
        assert_eq!(rust_ident("self"), "self_");
        assert_eq!(rust_ident("super"), "super_");
        assert_eq!(rust_ident("Self"), "Self_");
        assert_eq!(rust_ident("_"), "__");
        assert_eq!(rust_ident("1st"), "_1st");
        assert_eq!(rust_ident(""), "_arg");
        assert_eq!(rust_ident("normal"), "normal");
        assert_eq!(rust_ident("type"), "r#type");
        assert_eq!(rust_ident("gen"), "r#gen");

        // Compile every keyword (both rawable and non-rawable) as a fn name and param under Rust 2024.
        let mut src = String::from("#![allow(non_snake_case, unused_variables, dead_code)]\n");
        for (i, kw) in
            RAWABLE_KEYWORDS.iter().copied().chain(["crate", "self", "super", "Self", "_", "1st", ""]).enumerate()
        {
            let id = rust_ident(kw);
            src.push_str(&format!("pub fn f_{i}({id}: i64) -> i64 {{ {id} }}\n"));
            if !kw.is_empty() && kw != "_" && kw != "1st" {
                src.push_str(&format!("pub mod m_{i} {{ pub fn {id}() {{}} }}\n"));
            }
        }
        let mut child = Command::new("rustc")
            .args(["--edition=2024", "--crate-type=lib", "--emit=metadata", "-o"])
            .arg(std::env::temp_dir().join(format!("fa-rust-ident-{}.rmeta", std::process::id())))
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("rustc must run");
        use std::io::Write;
        child.stdin.take().unwrap().write_all(src.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        let _ = std::fs::remove_file(std::env::temp_dir().join(format!("fa-rust-ident-{}.rmeta", std::process::id())));
        assert!(
            out.status.success(),
            "rustc rejected generated identifiers:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
