//! Runs the commands of `[custom] actions`.
//!
//! The `run` command line is split into arguments first (no shell is
//! involved), and only then are the placeholders replaced, so a file name can
//! never be split or interpreted, whatever characters it contains:
//!
//! - `{targets}`: every selected item, or the focused item when nothing is
//!   selected; an argument containing it is repeated per item
//! - `{target1}`, `{target2}`, ...: the N-th selected item (in selection order)
//! - `{focused}`: the item under the cursor
//! - `{cwd}`: the folder being browsed
//!
//! An argument that is `~` or starts with `~/` (or `~\` on Windows) gets the
//! home directory in its place.
//!
//! `type` / `ext` filters apply to the targets: when any of them does not
//! match, nothing runs and the status bar says how many did not match.
//!
//! Actions are refused while elio itself runs elevated (through sudo or doas),
//! so they never inherit root privileges.

use crate::app::{App, PendingTerminalTask};
use crate::background_jobs::job_requests::{
    DestinationCommandRecipient, DestinationCommandRequest,
};
use crate::background_jobs::job_results::DestinationCommandBuild;
use crate::config::{CustomAction, CustomActionMode, CustomChip, TabDestination};
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Background actions that have not exited yet, and an action waiting for its
/// `workdir` command.
#[derive(Default)]
pub(crate) struct CustomRuns {
    running: Vec<RunningCommand>,
    /// `Running <program>…` for the status bar, empty when nothing runs.
    label: String,
    pending_workdir: Option<PendingWorkdir>,
}

struct RunningCommand {
    program: OsString,
    done: Receiver<io::Result<ExitStatus>>,
    /// Shown instead of `Running <program>…` while it runs.
    chip: Option<CustomChip>,
    /// Status message after a successful run.
    completion: Option<String>,
}

/// An action whose arguments are ready, waiting for its `workdir` command.
struct PendingWorkdir {
    token: u64,
    index: usize,
    argv: Vec<OsString>,
    fallback: Option<TabDestination>,
}

impl CustomRuns {
    fn update_label(&mut self) {
        self.label = running_label(
            self.running
                .iter()
                .filter(|run| run.chip.is_none())
                .map(|run| program_label(&run.program)),
        );
    }

    /// Registers a running background action whose exit the caller reports
    /// through the returned sender.
    #[cfg(test)]
    pub(crate) fn push_running_for_test(
        &mut self,
        program: &str,
        chip: Option<CustomChip>,
        completion: Option<&str>,
    ) -> mpsc::Sender<io::Result<ExitStatus>> {
        let (sender, done) = mpsc::channel();
        self.running.push(RunningCommand {
            program: program.into(),
            done,
            chip,
            completion: completion.map(str::to_string),
        });
        self.update_label();
        sender
    }

    /// The chips of running actions, in start order, each with how many runs
    /// share it.
    pub(crate) fn chips(&self) -> Vec<(&CustomChip, usize)> {
        let mut chips: Vec<(&CustomChip, usize)> = Vec::new();
        for chip in self.running.iter().filter_map(|run| run.chip.as_ref()) {
            match chips.iter_mut().find(|(known, _)| *known == chip) {
                Some((_, count)) => *count += 1,
                None => chips.push((chip, 1)),
            }
        }
        chips
    }
}

/// The text of a custom action chip: ` text ` or ` text ×N `.
pub(crate) fn chip_label(chip: &CustomChip, count: usize) -> String {
    if count > 1 {
        format!(" {} ×{count} ", chip.text)
    } else {
        format!(" {} ", chip.text)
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
    pub(crate) fn run_custom_action(&mut self, index: u16) {
        let index = usize::from(index);
        let Some(action) = crate::config::custom().actions.get(index) else {
            return;
        };
        if running_elevated() {
            self.status = format!(
                "{}: custom actions are unavailable while elio runs elevated",
                action.label
            );
            return;
        }

        let focused = self.selected_entry().map(|entry| entry.path.clone());
        let selected = self.selected_paths_in_selection_order();
        let targets = if selected.is_empty() {
            focused.iter().cloned().collect()
        } else {
            selected
        };
        if let Some(message) = self.filter_mismatch(action, &targets) {
            self.status = message;
            return;
        }

        let cwd = self.file_browser.cwd.clone();
        let home = dirs::home_dir();
        let context = RunContext {
            cwd: &cwd,
            targets: &targets,
            focused: focused.as_deref(),
            home: home.as_deref(),
        };
        let argv = match build_command(&action.run, &context) {
            Ok(argv) => argv,
            Err(error) => {
                self.status = format!("{}: {error}", action.label);
                return;
            }
        };

        match action.workdir.clone() {
            None => self.launch_custom_action(index, argv, cwd),
            Some(workdir) => {
                self.resolve_custom_workdir(index, argv, workdir.destination, workdir.fallback)
            }
        }
    }

    /// A status message when some targets do not pass the action's `type` /
    /// `ext` filters, or `None` when the action may run.
    fn filter_mismatch(&self, action: &CustomAction, targets: &[PathBuf]) -> Option<String> {
        if action.types.is_empty() && action.exts.is_empty() {
            return None;
        }
        if targets.is_empty() {
            return Some(format!("{}: no item to run on", action.label));
        }
        let mismatched = targets
            .iter()
            .filter(|path| !self.target_matches(path, action))
            .count();
        match (mismatched, targets.len()) {
            (0, _) => None,
            (1, 1) => Some(format!("{}: the item doesn't match", action.label)),
            (mismatched, total) => Some(format!(
                "{}: {mismatched} of {total} items don't match",
                action.label
            )),
        }
    }

    fn target_matches(&self, path: &Path, action: &CustomAction) -> bool {
        let listed = self
            .file_browser
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .cloned();
        let entry = listed.or_else(|| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            crate::filesystem::entry_from_path(path.to_path_buf(), name).ok()
        });
        entry.is_some_and(|entry| {
            crate::opening::entry_matches_filters(&entry, &action.types, &action.exts)
        })
    }

    /// Finds the directory for `workdir`, running its command in the
    /// background when needed, then launches the action there.
    fn resolve_custom_workdir(
        &mut self,
        index: usize,
        argv: Vec<OsString>,
        destination: TabDestination,
        fallback: Option<TabDestination>,
    ) {
        let label = &crate::config::custom().actions[index].label;
        match destination {
            TabDestination::Path(path) if path.is_dir() => {
                self.launch_custom_action(index, argv, path);
            }
            TabDestination::Path(path) => match fallback {
                Some(fallback) => self.resolve_custom_workdir(index, argv, fallback, None),
                None => {
                    self.status = format!(
                        "{label}: working directory not found: {}",
                        crate::filesystem::display_path(&path)
                    );
                }
            },
            TabDestination::Command(command) => {
                self.destination_command_token = self.destination_command_token.wrapping_add(1);
                let token = self.destination_command_token;
                let submitted =
                    self.job_scheduler
                        .submit_destination_command(DestinationCommandRequest {
                            token,
                            recipient: DestinationCommandRecipient::CustomAction,
                            label: label.clone(),
                            command,
                            cwd: self.file_browser.cwd.clone(),
                        });
                if submitted {
                    self.custom_runs.pending_workdir = Some(PendingWorkdir {
                        token,
                        index,
                        argv,
                        fallback,
                    });
                    self.status.clear();
                } else {
                    match fallback {
                        Some(fallback) => self.resolve_custom_workdir(index, argv, fallback, None),
                        None => {
                            self.status =
                                format!("{label}: could not run the working directory command");
                        }
                    }
                }
            }
        }
    }

    /// Continues an action once its `workdir` command has finished.
    pub(crate) fn apply_custom_action_workdir_result(
        &mut self,
        build: DestinationCommandBuild,
    ) -> bool {
        if self
            .custom_runs
            .pending_workdir
            .as_ref()
            .is_none_or(|pending| pending.token != build.token)
        {
            return false;
        }
        let pending = self
            .custom_runs
            .pending_workdir
            .take()
            .expect("matching pending workdir was checked");
        match (build.result, pending.fallback) {
            (Ok(path), _) => self.launch_custom_action(pending.index, pending.argv, path),
            (Err(_), Some(fallback)) => {
                self.resolve_custom_workdir(pending.index, pending.argv, fallback, None);
            }
            (Err(error), None) => {
                self.status = format!(
                    "{}: working directory command failed: {error}",
                    crate::config::custom().actions[pending.index].label
                );
            }
        }
        true
    }

    fn launch_custom_action(&mut self, index: usize, mut argv: Vec<OsString>, workdir: PathBuf) {
        let action = &crate::config::custom().actions[index];
        let program = argv.remove(0);
        let started = match action.mode {
            CustomActionMode::Terminal => {
                self.pending_terminal_task = Some(PendingTerminalTask::RunCommand {
                    program,
                    args: argv,
                    cwd: workdir,
                    completion: action.completion.clone(),
                });
                Ok(())
            }
            CustomActionMode::Background => {
                spawn_background(&program, &argv, &workdir).map(|done| {
                    self.custom_runs.running.push(RunningCommand {
                        program,
                        done,
                        chip: action.chip.clone(),
                        completion: action.completion.clone(),
                    });
                    self.custom_runs.update_label();
                })
            }
            CustomActionMode::Detached => spawn_detached(&program, &argv, &workdir),
        };
        match started {
            Ok(()) => {
                if action.clear_selection {
                    self.clear_selection();
                }
                self.status.clear();
            }
            Err(error) => self.status = format!("{}: {error}", action.label),
        }
    }

    /// Collects background actions that exited. Returns whether any did.
    pub(crate) fn process_custom_runs(&mut self) -> bool {
        let mut finished = false;
        let mut messages = Vec::new();
        self.custom_runs
            .running
            .retain(|run| match run.done.try_recv() {
                Ok(result) => {
                    finished = true;
                    messages.extend(
                        finished_message(&run.program, &result).or_else(|| run.completion.clone()),
                    );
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
        if let Some(message) = messages.pop() {
            self.status = message;
        }
        // The watcher usually catches the change already; this makes sure.
        let _ = self.reload();
        true
    }

    /// The status bar text: the running actions first, then the status.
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
    pub(crate) focused: Option<&'a Path>,
    pub(crate) home: Option<&'a Path>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Piece<'a> {
    Text(&'a str),
    Cwd,
    Targets,
    TargetN(usize),
    Focused,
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

    if pieces.contains(&Piece::Targets) {
        if context.targets.is_empty() {
            return Err("{targets} needs a selected or focused item".to_string());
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
            Piece::Targets => arg.push(target.expect("{targets} is rendered once per target")),
            Piece::TargetN(n) => match context.targets.get(n - 1) {
                Some(path) => arg.push(path),
                None => {
                    return Err(format!(
                        "{{target{n}}} needs at least {n} selected item{}",
                        if *n == 1 { "" } else { "s" }
                    ));
                }
            },
            Piece::Focused => match context.focused {
                Some(path) => arg.push(path),
                None => return Err("{focused} needs an item under the cursor".to_string()),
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
        "targets" => Some(Piece::Targets),
        "focused" => Some(Piece::Focused),
        _ => name
            .strip_prefix("target")
            .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|digits| digits.parse::<usize>().ok())
            .filter(|n| *n >= 1)
            .map(Piece::TargetN),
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
/// run with elevated privileges, so custom actions refuse to start them.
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

/// `mode = "background"`: start detached from elio's terminal (own process
/// group, no terminal I/O). A thread waits for it and reports the exit status
/// on the returned channel.
fn spawn_background(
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

/// `mode = "detached"`: start detached and forget it. A thread still reaps
/// the process so it does not linger as a zombie.
fn spawn_detached(program: &OsStr, args: &[OsString], cwd: &Path) -> io::Result<()> {
    let mut command = external_command(program, args, cwd);
    crate::opening::prepare_detached_command(&mut command);
    let mut child = command.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// `mode = "terminal"`: run in the real terminal while the TUI is suspended.
pub(crate) fn run_in_terminal(
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> io::Result<ExitStatus> {
    external_command(program, args, cwd).status()
}

/// Shown on a cleared screen while a terminal action has the terminal.
pub(crate) fn running_banner(program: &OsStr) -> String {
    format!("Running {}…\r\n", program_label(program))
}

/// Status message after an action exited, if there is anything to report.
pub(crate) fn finished_message(program: &OsStr, result: &io::Result<ExitStatus>) -> Option<String> {
    let label = program_label(program);
    match result {
        Ok(status) if status.success() => None,
        Ok(status) => Some(format!("{label} {status}")),
        Err(error) => Some(format!("{label}: {error}")),
    }
}

#[cfg(test)]
#[path = "tests/custom_actions.rs"]
mod tests;
