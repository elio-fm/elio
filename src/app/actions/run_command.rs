//! Runs the external commands bound in `[keys] run`.
//!
//! The command line is split into arguments first (no shell is involved), and
//! only then are the placeholders replaced, so a file name can never be split
//! or interpreted, whatever characters it contains:
//!
//! - `{cwd}`: the folder being browsed
//! - `{path}`: every selected item, or the hovered item when nothing is
//!   selected; an argument containing it is repeated per item
//! - `{path1}`, `{path2}`, ...: the N-th selected item (in selection order)
//! - `{hovered}`: the item under the cursor
//!
//! An argument that is `~` or starts with `~/` (or `~\` on Windows) gets the
//! home directory in its place.
//!
//! `clear_selection = true` clears the selection once the command has been
//! started (detached) or handed to the terminal.
//!
//! Commands are refused while elio itself runs elevated (through sudo or
//! doas), so they never inherit root privileges.
//!
//! While a detached command runs, the status bar shows `Running <program>…`;
//! the label goes away when it exits (a failure leaves its exit status in the
//! status bar), and the folder is reloaded.

use crate::app::{App, PendingTerminalTask};
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Detached commands that have not exited yet.
#[derive(Default)]
pub(crate) struct CustomRuns {
    running: Vec<RunningCommand>,
    /// `Running <program>…` for the status bar, empty when nothing runs.
    label: String,
}

struct RunningCommand {
    program: OsString,
    done: Receiver<io::Result<ExitStatus>>,
}

impl CustomRuns {
    fn update_label(&mut self) {
        self.label = running_label(self.running.iter().map(|run| program_label(&run.program)));
    }
}

/// `Running a, b…` with each program named once, or empty for no programs.
pub(crate) fn running_label(programs: impl Iterator<Item = String>) -> String {
    let mut names: Vec<String> = Vec::new();
    for program in programs {
        if !names.contains(&program) {
            names.push(program);
        }
    }
    if names.is_empty() {
        String::new()
    } else {
        format!("Running {}…", names.join(", "))
    }
}

impl App {
    pub(crate) fn run_custom_command(&mut self, index: u16) {
        let Some(binding) = crate::config::key_bindings().run.get(usize::from(index)) else {
            return;
        };
        if running_elevated() {
            self.status = "run: commands are unavailable while elio runs elevated".to_string();
            return;
        }

        let hovered = self.selected_entry().map(|entry| entry.path.clone());
        let selected = self.selected_paths_in_selection_order();
        let targets = if selected.is_empty() {
            hovered.iter().cloned().collect()
        } else {
            selected
        };
        let cwd = self.file_browser.cwd.clone();
        let home = dirs::home_dir();
        let context = RunContext {
            cwd: &cwd,
            targets: &targets,
            hovered: hovered.as_deref(),
            home: home.as_deref(),
        };

        let mut argv = match build_command(&binding.command, &context) {
            Ok(argv) => argv,
            Err(error) => {
                self.status = format!("run: {error}");
                return;
            }
        };
        let program = argv.remove(0);

        if binding.detach {
            match spawn_detached(&program, &argv, &cwd) {
                Ok(done) => {
                    if binding.clear_selection {
                        self.clear_selection();
                    }
                    self.custom_runs
                        .running
                        .push(RunningCommand { program, done });
                    self.custom_runs.update_label();
                    self.status.clear();
                }
                Err(error) => self.status = format!("{}: {error}", program_label(&program)),
            }
        } else {
            if binding.clear_selection {
                self.clear_selection();
            }
            self.pending_terminal_task = Some(PendingTerminalTask::RunCommand {
                program,
                args: argv,
                cwd,
            });
            self.status.clear();
        }
    }

    /// Collects detached commands that exited. Returns whether any did.
    pub(crate) fn process_custom_runs(&mut self) -> bool {
        let mut finished = false;
        let mut failures = Vec::new();
        self.custom_runs
            .running
            .retain(|run| match run.done.try_recv() {
                Ok(result) => {
                    finished = true;
                    failures.extend(finished_message(&run.program, &result));
                    false
                }
                Err(TryRecvError::Empty) => true,
                Err(TryRecvError::Disconnected) => {
                    finished = true;
                    false
                }
            });
        if !finished {
            return false;
        }
        self.custom_runs.update_label();
        if let Some(message) = failures.pop() {
            self.status = message;
        }
        // The watcher usually catches the change already; this makes sure.
        let _ = self.reload();
        true
    }

    /// The status bar text: the running commands first, then the status.
    pub(crate) fn status_with_custom_runs(&self) -> Cow<'_, str> {
        let running = &self.custom_runs.label;
        let status = self.status_message();
        match (running.is_empty(), status.is_empty()) {
            (true, _) => Cow::Borrowed(status),
            (false, true) => Cow::Borrowed(running),
            (false, false) => Cow::Owned(format!("{running} · {status}")),
        }
    }
}

pub(crate) struct RunContext<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) targets: &'a [PathBuf],
    pub(crate) hovered: Option<&'a Path>,
    pub(crate) home: Option<&'a Path>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Piece<'a> {
    Text(&'a str),
    Cwd,
    Path,
    PathN(usize),
    Hovered,
}

/// Builds the argv (program first) for `command`.
pub(crate) fn build_command(command: &str, context: &RunContext) -> Result<Vec<OsString>, String> {
    let mut argv = Vec::new();
    for token in crate::opening::tokenize_command(command) {
        expand_token(&token, context, &mut argv)?;
    }
    if argv.is_empty() {
        return Err("empty command".to_string());
    }
    Ok(argv)
}

fn expand_token(token: &str, context: &RunContext, out: &mut Vec<OsString>) -> Result<(), String> {
    let (home, body) = match context.home {
        Some(home) if is_home_token(token) => (Some(home), &token[1..]),
        _ => (None, token),
    };
    let pieces = split_pieces(body);

    if pieces.contains(&Piece::Path) {
        if context.targets.is_empty() {
            return Err("{path} needs a selected or hovered item".to_string());
        }
        for target in context.targets {
            out.push(render(home, &pieces, context, Some(target))?);
        }
    } else {
        out.push(render(home, &pieces, context, None)?);
    }
    Ok(())
}

fn is_home_token(token: &str) -> bool {
    token == "~" || token.starts_with("~/") || (cfg!(windows) && token.starts_with("~\\"))
}

fn render(
    home: Option<&Path>,
    pieces: &[Piece],
    context: &RunContext,
    target: Option<&Path>,
) -> Result<OsString, String> {
    let mut arg = home.map(OsString::from).unwrap_or_default();
    for piece in pieces {
        match piece {
            Piece::Text(text) => arg.push(text),
            Piece::Cwd => arg.push(context.cwd),
            Piece::Path => arg.push(target.expect("{path} is rendered once per target")),
            Piece::PathN(n) => match context.targets.get(n - 1) {
                Some(path) => arg.push(path),
                None => {
                    return Err(format!(
                        "{{path{n}}} needs at least {n} selected item{}",
                        if *n == 1 { "" } else { "s" }
                    ));
                }
            },
            Piece::Hovered => match context.hovered {
                Some(path) => arg.push(path),
                None => return Err("{hovered} needs an item under the cursor".to_string()),
            },
        }
    }
    Ok(arg)
}

/// Splits a token into literal text and placeholders. Unknown `{...}` text
/// is kept literally.
fn split_pieces(token: &str) -> Vec<Piece<'_>> {
    let mut pieces = Vec::new();
    let mut rest = token;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let placeholder = after
            .find('}')
            .and_then(|end| parse_placeholder(&after[..end]).map(|piece| (piece, end)));
        match placeholder {
            Some((piece, end)) => {
                if start > 0 {
                    pieces.push(Piece::Text(&rest[..start]));
                }
                pieces.push(piece);
                rest = &after[end + 1..];
            }
            None => {
                pieces.push(Piece::Text(&rest[..=start]));
                rest = after;
            }
        }
    }
    if !rest.is_empty() {
        pieces.push(Piece::Text(rest));
    }
    pieces
}

fn parse_placeholder(name: &str) -> Option<Piece<'static>> {
    match name {
        "cwd" => Some(Piece::Cwd),
        "path" => Some(Piece::Path),
        "hovered" => Some(Piece::Hovered),
        _ => name
            .strip_prefix("path")
            .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|digits| digits.parse::<usize>().ok())
            .filter(|n| *n >= 1)
            .map(Piece::PathN),
    }
}

fn program_label(program: &OsStr) -> String {
    Path::new(program)
        .file_name()
        .unwrap_or(program)
        .to_string_lossy()
        .into_owned()
}

fn external_command(program: &OsStr, args: &[OsString], cwd: &Path) -> Command {
    let mut command = Command::new(program);
    command.args(args).current_dir(cwd);
    #[cfg(unix)]
    command.env("PWD", cwd);
    command
}

/// Whether elio itself was started through sudo or doas. Commands would then
/// run with elevated privileges, so `[keys] run` refuses to start them.
#[cfg(unix)]
fn running_elevated() -> bool {
    use crate::elevated_session::{InvocationContext, context};

    matches!(
        context(),
        InvocationContext::Elevated(_) | InvocationContext::ElevatedUnresolved
    )
}

#[cfg(not(unix))]
fn running_elevated() -> bool {
    false
}

/// `detach = true`: start detached from elio's terminal (own process group,
/// no terminal I/O). A thread waits for it and reports the exit status on the
/// returned channel.
fn spawn_detached(
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> io::Result<Receiver<io::Result<ExitStatus>>> {
    let mut command = external_command(program, args, cwd);
    crate::opening::prepare_detached_command(&mut command);
    let mut child = command.spawn()?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(child.wait());
    });
    Ok(receiver)
}

/// `detach = false`: run in the real terminal while the TUI is suspended.
pub(crate) fn run_in_terminal(
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> io::Result<ExitStatus> {
    external_command(program, args, cwd).status()
}

/// Shown on a cleared screen while a blocking run has the terminal.
pub(crate) fn running_banner(program: &OsStr) -> String {
    format!("Running {}…\r\n", program_label(program))
}

/// Status message after a blocking run, if there is anything to report.
pub(crate) fn finished_message(program: &OsStr, result: &io::Result<ExitStatus>) -> Option<String> {
    let label = program_label(program);
    match result {
        Ok(status) if status.success() => None,
        Ok(status) => Some(format!("{label} {status}")),
        Err(error) => Some(format!("{label}: {error}")),
    }
}

#[cfg(test)]
#[path = "tests/run_command.rs"]
mod tests;
