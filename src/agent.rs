//! Hands TASK.md to a coding agent CLI and lets it edit the crate.

use anyhow::{Context, Result, ensure};
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// Presets for agents we know; anything else is run as given, with the prompt on stdin.
pub fn argv(spec: &str) -> Vec<String> {
    let preset: &[&str] = match spec {
        "claude" => &[
            "claude",
            "-p",
            "--permission-mode",
            "acceptEdits",
            "--allowedTools",
            "Read Edit Write Glob Grep Bash(cargo check:*) Bash(cargo build:*) Bash(cargo test:*) Bash(cargo fmt:*)",
        ],
        // `codex exec` dropped `--full-auto` in 0.147; `--sandbox workspace-write` is what it meant.
        "codex" => &["codex", "exec", "--sandbox", "workspace-write", "-"],
        _ => &[],
    };
    if preset.is_empty() {
        spec.split_whitespace().map(String::from).collect()
    } else {
        preset.iter().map(|s| s.to_string()).collect()
    }
}

fn spawn(argv: &[String], dir: &Path, log: &File) -> std::io::Result<Child> {
    Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(dir)
        .env_remove("CLAUDECODE")
        .stdin(Stdio::piped())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .spawn()
}

pub fn run(spec: &str, dir: &Path, prompt: &str, log_path: &Path) -> Result<()> {
    let argv = argv(spec);
    ensure!(!argv.is_empty(), "empty --agent");
    let log = File::create(log_path)?;
    let mut child = match spawn(&argv, dir, &log) {
        // npm-installed agents are .cmd shims on Windows; let cmd.exe find them.
        Err(e) if e.kind() == ErrorKind::NotFound && cfg!(windows) => {
            let mut wrapped = vec!["cmd".to_string(), "/C".to_string()];
            wrapped.extend(argv.iter().cloned());
            spawn(&wrapped, dir, &log)
        }
        other => other,
    }
    .with_context(|| format!("couldn't start the agent ({}); is it installed and on PATH?", argv[0]))?;
    // From a thread: an agent that never reads its stdin, or has already exited, mustn't leave us stuck or
    // hide why it exited behind a broken pipe.
    let sender = child.stdin.take().map(|mut stdin| {
        let prompt = prompt.to_owned();
        std::thread::spawn(move || stdin.write_all(prompt.as_bytes()))
    });
    let status = child.wait()?;
    // one still writing is left alone: something else may hold the agent's stdin open
    let sent = sender.filter(|t| t.is_finished()).and_then(|t| t.join().ok());
    ensure!(
        status.success(),
        "the agent exited with {status}. Log: {}\n{}",
        log_path.display(),
        log_tail(log_path, 15)
    );
    match sent {
        Some(Err(e)) if e.kind() != ErrorKind::BrokenPipe => Err(e).context("couldn't hand the task to the agent"),
        _ => Ok(()),
    }
}

/// The last `n` lines of the agent's log. A console writes the machine's own code page (the OEM one on
/// Windows), which isn't UTF-8: the log is read as bytes, with what doesn't decode shown as �.
fn log_tail(path: &Path, n: usize) -> String {
    crate::util::tail(&String::from_utf8_lossy(&fs::read(path).unwrap_or_default()), n)
}

#[cfg(test)]
mod tests {
    #[test]
    fn presets_and_custom() {
        assert_eq!(super::argv("claude")[0], "claude");
        assert_eq!(super::argv("codex"), ["codex", "exec", "--sandbox", "workspace-write", "-"]);
        assert_eq!(super::argv("aider --yes"), ["aider", "--yes"]);
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("fa-agent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_log_in_the_consoles_code_page_still_shows_its_tail() {
        let dir = temp("log");
        let log = dir.join("agent.log");
        // "non è riconosciuto" in Windows-1252 and CP850: the è is not UTF-8
        std::fs::write(&log, b"first\nnon \xe8 riconosciuto come comando\n").unwrap();
        let tail = super::log_tail(&log, 1);
        assert!(tail.starts_with("non ") && tail.ends_with(" riconosciuto come comando"), "{tail}");
        assert_eq!(super::log_tail(&dir.join("missing.log"), 15), "");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_agent_that_exits_without_reading_its_prompt_is_reported_by_its_exit() {
        let dir = temp("exit");
        // bigger than a pipe holds, so the write can't just land in the buffer
        let prompt = "x".repeat(1 << 20);
        let spec = if cfg!(windows) { "cmd /C exit 3" } else { "false" };
        let err = super::run(spec, &dir, &prompt, &dir.join("agent.log")).unwrap_err().to_string();
        assert!(err.starts_with("the agent exited with"), "{err}");
        assert!(err.contains("agent.log"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
