use super::*;

fn plain(spans: &[Span<'_>]) -> String {
    spans.iter().map(|span| span.content.as_ref()).collect()
}

#[test]
fn truecolor_and_font_styles_become_span_styles() {
    let spans = ansi_line_spans("\x1b[38;2;249;38;114mfn\x1b[0m \x1b[1;3;38;5;81mmain\x1b[0m()");

    assert_eq!(plain(&spans), "fn main()");
    assert_eq!(spans[0].style.fg, Some(Color::Rgb(249, 38, 114)));
    assert_eq!(spans[1].style, Style::default());
    assert_eq!(spans[2].style.fg, Some(Color::Indexed(81)));
    assert!(
        spans[2]
            .style
            .add_modifier
            .contains(Modifier::BOLD | Modifier::ITALIC)
    );
    assert_eq!(spans[3].style, Style::default());
}

#[test]
fn backgrounds_and_other_escapes_are_dropped() {
    let spans = ansi_line_spans("\x1b[48;2;1;2;3m\x1b[32mok\x1b]8;;x\x07\x1b[K");

    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].style.fg, Some(Color::Indexed(2)));
    assert_eq!(spans[0].style.bg, None);
    assert_eq!(plain(&spans), "ok");
}

#[test]
fn bat_is_not_used_unless_advanced_preview_is_enabled() {
    assert!(!crate::config::ui().advanced_preview);
    assert!(render_bat_code_preview("main.rs", "fn main() {}\n", 100, &|| false).is_none());
}
