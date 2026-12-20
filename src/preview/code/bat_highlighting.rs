//! Source previews highlighted by `bat`.
//!
//! With `[ui] advanced_preview = true` and `bat` (or Debian's `batcat`) on
//! `PATH`, source files are piped through `bat --color=always`, so the colors
//! come from bat's own theme (`--theme` in bat's config file, or custom
//! `.tmTheme` files added with `bat cache --build`). The ANSI output is turned
//! into styled spans; elio's line numbers and tab handling stay. If bat is
//! missing or fails, the built-in highlighting is used.

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    sync::OnceLock,
};

fn bat_program() -> Option<&'static str> {
    static PROGRAM: OnceLock<Option<&'static str>> = OnceLock::new();
    *PROGRAM.get_or_init(|| {
        // Debian and Ubuntu install it as `batcat`.
        ["bat", "batcat"]
            .into_iter()
            .find(|program| crate::terminal_images::command_exists(program))
    })
}

/// Highlights `text` with bat, detecting the language from `file_name`.
/// Returns `None` when bat is disabled, missing or fails.
pub(crate) fn render_bat_code_preview<F>(
    file_name: &str,
    text: &str,
    line_limit: usize,
    canceled: &F,
) -> Option<Vec<Line<'static>>>
where
    F: Fn() -> bool,
{
    if !crate::config::ui().advanced_preview {
        return None;
    }
    let program = bat_program()?;
    let source_lines = crate::preview::collect_preview_lines_with_limit(
        text,
        crate::preview::clamp_code_preview_line_limit(line_limit),
    );
    if source_lines.is_empty() {
        return None;
    }
    let mut input = source_lines.join("\n");
    input.push('\n');

    let mut child = Command::new(program)
        .args([
            "--color=always",
            "--style=plain",
            "--paging=never",
            "--wrap=never",
            "--tabs=0",
            "--file-name",
            file_name,
            "-",
        ])
        .env("COLORTERM", "truecolor")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    // Write from another thread so a full stdout pipe cannot deadlock us.
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut output = Vec::new();
    let read = child.stdout.take()?.read_to_end(&mut output);
    let status = child.wait().ok()?;
    let _ = writer.join();
    if read.is_err() || !status.success() || canceled() {
        return None;
    }

    let output = String::from_utf8_lossy(&output);
    let number_width = crate::preview::line_number_width(source_lines.len());
    let tab_width = crate::config::preview().tab_width;
    let mut rendered = Vec::with_capacity(source_lines.len());
    for (index, line) in output.lines().take(source_lines.len()).enumerate() {
        let mut spans = vec![crate::preview::line_number_span(index + 1, number_width)];
        spans.extend(ansi_line_spans(line));
        crate::preview::text_rendering::expand_tabs_in_spans(&mut spans[1..], tab_width);
        rendered.push(Line::from(spans));
    }
    Some(rendered)
}

/// Splits one line of ANSI-colored text into styled spans. Only SGR
/// (`ESC [ … m`) sequences are applied: foreground colors and font styles.
/// Backgrounds are ignored so the preview keeps its own; any other escape
/// sequence is dropped.
pub(crate) fn ansi_line_spans(line: &str) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut style = Style::default();
    let mut text = String::new();
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            text.push(ch);
            continue;
        }
        match chars.peek() {
            Some('[') => {}
            Some(']') => {
                // OSC: skip up to BEL or ESC \.
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
                continue;
            }
            _ => {
                chars.next();
                continue;
            }
        }
        chars.next();
        let mut params = String::new();
        let mut final_byte = None;
        for c in chars.by_ref() {
            if ('\x40'..='\x7e').contains(&c) {
                final_byte = Some(c);
                break;
            }
            params.push(c);
        }
        if final_byte != Some('m') {
            continue;
        }
        let next = apply_sgr(style, &params);
        if next != style && !text.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut text), style));
        }
        style = next;
    }
    if !text.is_empty() {
        spans.push(Span::styled(text, style));
    }
    spans
}

fn apply_sgr(mut style: Style, params: &str) -> Style {
    let codes: Vec<u16> = params
        .split(';')
        .map(|code| code.parse().unwrap_or(0))
        .collect();
    let mut i = 0;
    while i < codes.len() {
        match codes[i] {
            0 => style = Style::default(),
            1 => style = style.add_modifier(Modifier::BOLD),
            2 => style = style.add_modifier(Modifier::DIM),
            3 => style = style.add_modifier(Modifier::ITALIC),
            4 => style = style.add_modifier(Modifier::UNDERLINED),
            22 => style = style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style = style.remove_modifier(Modifier::ITALIC),
            24 => style = style.remove_modifier(Modifier::UNDERLINED),
            code @ 30..=37 => style = style.fg(Color::Indexed((code - 30) as u8)),
            code @ 90..=97 => style = style.fg(Color::Indexed((code - 90 + 8) as u8)),
            39 => style.fg = None,
            code @ (38 | 48) => {
                let is_foreground = code == 38;
                let color = match codes.get(i + 1) {
                    Some(5) => {
                        let index = codes.get(i + 2).copied().unwrap_or(0);
                        i += 2;
                        Some(Color::Indexed(index.min(255) as u8))
                    }
                    Some(2) => {
                        let channel =
                            |offset| codes.get(i + offset).copied().unwrap_or(0).min(255) as u8;
                        let color = Color::Rgb(channel(2), channel(3), channel(4));
                        i += 4;
                        Some(color)
                    }
                    _ => None,
                };
                if is_foreground && let Some(color) = color {
                    style = style.fg(color);
                }
            }
            _ => {}
        }
        i += 1;
    }
    style
}

#[cfg(test)]
#[path = "tests/bat_highlighting.rs"]
mod tests;
