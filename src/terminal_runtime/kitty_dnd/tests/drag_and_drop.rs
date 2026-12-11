use super::*;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Default)]
struct CapturedOutput(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn outgoing_drag_restores_hover_after_end_error_and_own_drop_data() {
    use crate::terminal_runtime::tui_drawing::ThreadedWriter;
    use ratatui::{Terminal, TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect};

    let output = CapturedOutput::default();
    let writer = ThreadedWriter::new(Box::new(output.clone()));
    let drainer = writer.drainer();
    let backend = CrosstermBackend::new(writer);
    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Fixed(Rect::new(0, 0, 80, 24)),
        },
    )
    .unwrap();
    let mut app = App::new_at(std::env::temp_dir()).unwrap();
    let mut drag = PendingDragOut::default();
    let mut drop = PendingDropIn::default();

    for ending in [
        KittyDndEvent::DragEnded { cancelled: true },
        KittyDndEvent::DragError {
            message: "failed".into(),
        },
        KittyDndEvent::DropData {
            mime_index: 0,
            paths: vec![],
            unsupported_schemes: vec![],
        },
    ] {
        output.0.lock().unwrap().clear();
        app.remember_drag_candidate(PathBuf::from("/tmp/example.txt"));
        handle_event(
            &mut terminal,
            &mut app,
            KittyDndEvent::DragOffer { x: 1, y: 1 },
            &mut drag,
            &mut drop,
        )
        .unwrap();
        drainer.drain();
        let started = output.0.lock().unwrap().clone();
        assert!(
            started
                .windows(start_drag_sequence().len())
                .any(|bytes| bytes == start_drag_sequence().as_bytes())
        );
        assert!(started.ends_with(b"\x1b[?1003l"));
        assert!(drag.active);
        handle_event(&mut terminal, &mut app, ending, &mut drag, &mut drop).unwrap();
        drainer.drain();
        assert!(output.0.lock().unwrap().ends_with(b"\x1b[?1003h"));
        assert!(!drag.active);
    }
}

#[test]
fn successful_own_drop_restores_hover_and_clears_drag() {
    use crate::terminal_runtime::tui_drawing::ThreadedWriter;
    use ratatui::{Terminal, TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect};

    let root = temp_path("own-drop-hover");
    let source_dir = root.join("source");
    let destination_dir = root.join("destination");
    fs::create_dir_all(&source_dir).unwrap();
    fs::create_dir_all(&destination_dir).unwrap();
    let source = source_dir.join("report.txt");
    fs::write(&source, "payload").unwrap();

    let output = CapturedOutput::default();
    let writer = ThreadedWriter::new(Box::new(output.clone()));
    let drainer = writer.drainer();
    let mut terminal = Terminal::with_options(
        CrosstermBackend::new(writer),
        TerminalOptions {
            viewport: Viewport::Fixed(Rect::new(0, 0, 80, 24)),
        },
    )
    .unwrap();
    let mut app = App::new_at(destination_dir.clone()).unwrap();
    let mut drag = PendingDragOut::default();
    let mut drop = PendingDropIn::default();
    app.remember_drag_candidate(source);
    handle_event(
        &mut terminal,
        &mut app,
        KittyDndEvent::DragOffer { x: 1, y: 1 },
        &mut drag,
        &mut drop,
    )
    .unwrap();
    drainer.drain();
    assert!(drag.active);
    assert!(output.0.lock().unwrap().ends_with(b"\x1b[?1003l"));

    handle_event(
        &mut terminal,
        &mut app,
        KittyDndEvent::DropOffer {
            mime_index: 0,
            operation: DndOperation::Copy,
            final_drop: true,
        },
        &mut drag,
        &mut drop,
    )
    .unwrap();
    drainer.drain();
    let bytes = output.0.lock().unwrap().clone();
    assert!(
        bytes
            .windows(finish_drop_sequence(DropFinish::Copy).len())
            .any(|window| window == finish_drop_sequence(DropFinish::Copy).as_bytes())
    );
    assert!(bytes.ends_with(b"\x1b[?1003h"));
    assert!(!drag.active);
    assert!(drag.paths.is_empty());
    assert!(drag.uri_list.is_empty());
    wait_for_paste(&mut app, &destination_dir.join("report.txt"));
    assert_eq!(
        fs::read_to_string(destination_dir.join("report.txt")).unwrap(),
        "payload"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn opening_overlay_cancels_active_drag_immediately() {
    let mut app = App::new_at(std::env::temp_dir()).expect("app should initialize");
    app.overlays.help = true;
    let mut pending_drag_out = PendingDragOut {
        active: true,
        paths: vec![PathBuf::from("/tmp/item")],
        uri_list: b"file:///tmp/item".to_vec(),
    };
    let mut output = Vec::new();

    assert!(
        cancel_active_drag_for_overlay(&mut output, &mut app, &mut pending_drag_out)
            .expect("overlay should cancel the active drag")
    );
    assert_eq!(
        output,
        format!("{}\x1b[?1003h", cancel_drag_sequence()).as_bytes()
    );
    assert!(!pending_drag_out.active);
    assert!(pending_drag_out.paths.is_empty());
    assert!(pending_drag_out.uri_list.is_empty());
}

#[test]
fn own_drop_uses_the_tab_active_when_the_drag_is_released() {
    let root = temp_path("own-drop-tabs");
    let source_dir = root.join("source");
    let destination_dir = root.join("destination");
    let source = source_dir.join("report.txt");
    fs::create_dir_all(&source_dir).unwrap();
    fs::create_dir_all(&destination_dir).unwrap();
    fs::write(&source, "payload").unwrap();

    let mut app = App::new_at(source_dir.clone()).expect("app should initialize");
    app.new_tab().expect("second tab should open");
    app.file_browser.cwd = destination_dir.clone();
    app.activate_tab(0).expect("source tab should activate");

    let mut pending_drag_out = PendingDragOut {
        active: true,
        paths: vec![source.clone()],
        uri_list: uri_list_payload(std::slice::from_ref(&source)),
    };
    app.activate_tab(1)
        .expect("destination tab should activate before drop");

    assert_eq!(app.file_browser.cwd, destination_dir);
    assert_eq!(
        finish_own_drop(&mut app, &mut pending_drag_out, ClipOp::Cut)
            .expect("own drop should prepare a move"),
        DropFinish::Move
    );
    wait_for_paste(&mut app, &destination_dir.join("report.txt"));

    assert!(!source.exists());
    assert_eq!(
        fs::read_to_string(destination_dir.join("report.txt")).unwrap(),
        "payload"
    );
    assert!(!pending_drag_out.active);
    assert!(pending_drag_out.paths.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn overlays_block_drag_and_drop() {
    let mut app = App::new_at(std::env::temp_dir()).expect("app should initialize");
    assert!(!app.blocks_file_drag_and_drop());

    app.overlays.help = true;
    assert!(app.blocks_file_drag_and_drop());
    app.overlays.help = false;

    app.open_create_prompt();
    assert!(app.blocks_file_drag_and_drop());
}

#[test]
fn unsupported_drop_scheme_status_names_one_or_many_schemes() {
    assert_eq!(
        unsupported_drop_scheme_status(&["trash".to_string()]),
        "Unsupported drop URI scheme: trash"
    );
    assert_eq!(
        unsupported_drop_scheme_status(&["trash".to_string(), "smb".to_string()]),
        "Unsupported drop URI schemes: trash, smb"
    );
}

#[test]
fn drag_card_cell_height_uses_real_terminal_pixels() {
    assert_eq!(drag_card_cell_height_from_dimensions(960, 40), Some(24.0));
    assert_eq!(drag_card_cell_height_from_dimensions(0, 40), None);
    assert_eq!(drag_card_cell_height_from_dimensions(960, 0), None);
}

#[test]
fn drag_icon_label_uses_name_for_single_item_and_count_for_many() {
    assert_eq!(
        drag_icon_label_with(&[PathBuf::from("/tmp/report.pdf")], |_| (
            "󰈙".to_string(),
            ratatui::style::Color::White,
        ))
        .as_text(),
        "󰈙 report.pdf"
    );
    assert_eq!(
        drag_icon_label_with(&[PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")], |_| (
            "󰈔".to_string(),
            ratatui::style::Color::White,
        ))
        .as_text(),
        "󰈔 2 items"
    );
}

#[test]
fn drag_icon_label_uses_multi_item_icon_for_mixed_selection() {
    let paths = [PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")];

    assert_eq!(
        drag_icon_label_with(&paths, |path| (
            if path.ends_with("a") { "󰉋" } else { "󰈔" }.to_string(),
            ratatui::style::Color::White,
        ))
        .as_text(),
        " 2 items"
    );
}

#[test]
fn drag_icon_label_uses_multi_folder_icon_for_different_folder_icons() {
    let root = std::env::temp_dir().join(format!(
        "elio-drag-icons-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let first = root.join("src");
    let second = root.join("docs");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();

    let label = drag_icon_label_with(&[first, second], |path| {
        let icon = if path.ends_with("src") {
            "󰉋"
        } else {
            "󰉓"
        };
        (icon.to_string(), ratatui::style::Color::White)
    })
    .as_text();
    fs::remove_dir_all(root).unwrap();

    assert_eq!(label, "󰉓 2 items");
}

#[test]
fn drag_icon_label_truncates_long_names() {
    assert_eq!(
        drag_icon_label_with(
            &[PathBuf::from(
                "/tmp/abcdefghijklmnopqrstuvwxyz0123456789.txt"
            )],
            |_| ("󰈔".to_string(), ratatui::style::Color::White)
        )
        .as_text(),
        "󰈔 abcdefghijklmnopqrstuvwxyz012..."
    );
}

fn temp_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "elio-kitty-dnd-{label}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ))
}

fn wait_for_paste(app: &mut App, destination: &Path) {
    for _ in 0..500 {
        let _ = app.process_background_jobs();
        if destination.exists() && app.file_operations.paste_progress().is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for drag-and-drop transfer");
}
