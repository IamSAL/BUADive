//! Words heard by Claude Code's own `/voice`, in a hidden session of the `claude` the user is logged in to.
//!
//! Holding is a held space bar, sent as a terminal's key repeat. The words appear in Claude Code's prompt,
//! are read off its screen, and the prompt is emptied again. Return is never pressed after words.
//! Claude Code records the Mac's default microphone itself.
use anyhow::{Context, Result, anyhow};
use parking_lot::Mutex;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ROWS: u16 = 40;
const COLS: u16 = 140;
const KEY_REPEAT: Duration = Duration::from_millis(40);
const CLEAR_PROMPT: &[u8] = b"\x15";
const LEVEL_BARS: &str = "▁▂▃▄▅▆▇█";

struct Session {
    screen: vt100::Parser,
    prompt_since: Option<Instant>,
    trusted: bool,
    held_since: Option<Instant>,
    closed: bool,
}

pub struct ClaudeVoice {
    keys: File,
    child: Child,
    session: Arc<Mutex<Session>>,
    started: Instant,
}

impl ClaudeVoice {
    pub fn start() -> Result<Self> {
        let folder = buadive_core::paths::local_data_root().context("Missing local application folder")?
            .join("BUADive-Computer").join("claude-voice");
        std::fs::create_dir_all(&folder)?;
        let (master, slave) = open_terminal()?;
        let mut command = Command::new(find_claude().context("Claude Code is not installed")?);
        command
            .args(["--strict-mcp-config", "--settings",
                r#"{"voice":{"enabled":true,"mode":"hold"},"disableAllHooks":true}"#])
            .current_dir(folder)
            .env("TERM", "xterm-256color")
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        // `/voice` needs the claude.ai login, so a key or another endpoint must not take its place.
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(|n| n.starts_with("CLAUDE") || n.starts_with("ANTHROPIC_")) {
                command.env_remove(name);
            }
        }
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        drop(command);
        let session = Arc::new(Mutex::new(Session {
            screen: vt100::Parser::new(ROWS, COLS, 0),
            prompt_since: None,
            trusted: false,
            held_since: None,
            closed: false,
        }));
        let keys = File::from(master);
        let (screen, output) = (Arc::clone(&session), keys.try_clone()?);
        std::thread::Builder::new().name("buadive-claude-voice".into()).spawn(move || run(output, &screen))?;
        Ok(Self { keys, child, session, started: Instant::now() })
    }

    /// Starts listening. A session that ended is opened again, at most every 30 seconds.
    pub fn hold(&mut self) {
        if self.session.lock().closed && self.started.elapsed() > Duration::from_secs(30) {
            match Self::start() {
                Ok(next) => *self = next,
                Err(e) => tracing::warn!("Claude Code dictation could not restart: {e:#}"),
            }
        }
        let mut session = self.session.lock();
        if session.held_since.is_none() && session.is_ready() {
            session.held_since = Some(Instant::now());
        }
    }

    /// Stops listening and returns the words, or `None` when Claude Code did not hear all of the speech.
    pub fn finish(&mut self, speech_started: Instant) -> Option<String> {
        let held = self.session.lock().held_since.take()?;
        let released = Instant::now();
        let mut transcribing = false;
        loop {
            std::thread::sleep(Duration::from_millis(25));
            let waited = released.elapsed();
            let session = self.session.lock();
            if session.closed { return None; }
            let shown = session.screen.screen().contents().to_lowercase();
            let busy = shown.contains("transcribing") || shown.contains("voice: processing");
            transcribing |= busy;
            if (transcribing && !busy) || (!busy && waited > Duration::from_millis(1500)) || waited > Duration::from_secs(6) {
                break;
            }
        }
        let words = self.words();
        for _ in 0..4 {
            if self.words().is_empty() { break; }
            let _ = self.keys.write_all(CLEAR_PROMPT);
            std::thread::sleep(Duration::from_millis(150));
        }
        (held <= speech_started && !words.is_empty()).then_some(words)
    }

    fn words(&self) -> String {
        prompt(self.session.lock().screen.screen()).unwrap_or_default()
    }
}

impl Drop for ClaudeVoice {
    fn drop(&mut self) {
        self.session.lock().closed = true;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Session {
    /// The prompt has to show for a second before it takes keys.
    fn is_ready(&self) -> bool {
        !self.closed && self.prompt_since.is_some_and(|t| t.elapsed() > Duration::from_secs(1))
    }
}

fn run(mut terminal: File, session: &Mutex<Session>) {
    let mut buffer = [0u8; 16_384];
    let mut last_key = Instant::now();
    loop {
        let mut poll = libc::pollfd { fd: terminal.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ready = unsafe { libc::poll(&mut poll, 1, 20) } > 0;
        if ready {
            match terminal.read(&mut buffer) {
                Ok(n) if n > 0 => {
                    let mut s = session.lock();
                    s.screen.process(&buffer[..n]);
                    if s.prompt_since.is_none() {
                        if prompt(s.screen.screen()).is_some() {
                            s.prompt_since = Some(Instant::now());
                        } else if !s.trusted && s.screen.screen().contents().contains("trust") {
                            // The first run asks whether to trust BUA Dive's own empty folder.
                            s.trusted = true;
                            let _ = terminal.write_all(b"\r");
                        }
                    }
                }
                _ => {
                    session.lock().closed = true;
                    return;
                }
            }
        }
        let s = session.lock();
        if s.closed { return; }
        let held = s.held_since.is_some();
        drop(s);
        if held && last_key.elapsed() >= KEY_REPEAT {
            last_key = Instant::now();
            let _ = terminal.write_all(b" ");
        }
    }
}

/// The words in Claude Code's input box: from the "❯" row under a rule to the next rule, without the
/// faint placeholder and the level bar. `None` when there is no input box.
fn prompt(screen: &vt100::Screen) -> Option<String> {
    let first = |row: u16| screen.cell(row, 0).map(|c| c.contents()).unwrap_or_default();
    let top = (1..ROWS).rev().find(|&row| first(row) == "❯" && first(row - 1) == "─")?;
    let mut words = String::new();
    let mut runs_on = false;
    for row in (top..ROWS).take_while(|&row| row == top || first(row) != "─") {
        let mut line = String::new();
        let mut filled = false;
        for cell in (2..COLS).filter_map(|col| screen.cell(row, col)) {
            let shown = !cell.dim() && cell.has_contents();
            filled = shown || cell.is_wide_continuation();
            if shown { line += &cell.contents(); } else if !cell.is_wide_continuation() { line.push(' '); }
        }
        if !runs_on { words.push(' '); }
        words += line.trim_end();
        runs_on = filled;
    }
    let end = |c: char| c.is_whitespace() || LEVEL_BARS.contains(c);
    Some(words.trim_end_matches(end).split_whitespace().collect::<Vec<_>>().join(" "))
}

fn open_terminal() -> Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave) = (0, 0);
    let mut size = libc::winsize { ws_row: ROWS, ws_col: COLS, ws_xpixel: 0, ws_ypixel: 0 };
    let opened = unsafe {
        libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut size)
    };
    if opened != 0 { return Err(anyhow!("could not open a terminal: {}", std::io::Error::last_os_error())); }
    unsafe {
        libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
        Ok((OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)))
    }
}

/// An app opened from Finder does not get the shell's PATH.
fn find_claude() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .chain([home.join(".local/bin"), home.join(".claude/local"), "/opt/homebrew/bin".into(), "/usr/local/bin".into()])
        .map(|dir| dir.join("claude"))
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(output: &str) -> Option<String> {
        let mut parser = vt100::Parser::new(ROWS, COLS, 0);
        parser.process(output.as_bytes());
        prompt(parser.screen())
    }

    #[test]
    fn reads_the_words_without_the_placeholder_or_level_bar() {
        let rule = "─".repeat(COLS as usize);
        assert_eq!(read("Welcome"), None);
        assert_eq!(read(&format!("{rule}❯ \x1b[2mTry \"fix errors\"\x1b[22m\r\n{rule}")).as_deref(), Some(""));
        assert_eq!(read(&format!("{rule}❯ open the settings ▃▅\r\n{rule}")).as_deref(), Some("open the settings"));
        assert_eq!(read(&format!("{rule}❯ open the\r\n  settings\r\n{rule}")).as_deref(), Some("open the settings"));
        let long = "a".repeat(COLS as usize - 2);
        assert_eq!(read(&format!("{rule}❯ {long}  bc\r\n{rule}")).as_deref(), Some(format!("{long}bc").as_str()));
    }
}
