mod support;

#[cfg(feature = "rich-media")]
use std::io::{Cursor, Write};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(feature = "agent-observability")]
use latte_lens::agent::*;
use latte_lens::navigation::AppOptions;
#[cfg(feature = "navigation-test-support")]
use latte_lens::navigation::NavigationSettings;
use latte_lens::{
    app::{
        App, ContentMode, FocusPane, GitRowKind, SearchMode, TabKind, TreeContextAction,
        TreeContextMenu, TreeScope,
    },
    config::TreeSide,
    preview::{HighlightKind, PreviewContent, PreviewProvider, PreviewRegistry, PreviewRequest},
    ui,
};
use ratatui::{
    Terminal,
    backend::TestBackend,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
    style::{Color, Modifier},
};
use support::TestRepo;
#[cfg(feature = "agent-observability")]
use support::agent::{FakeAdapter, digest};
use unicode_width::UnicodeWidthStr;

#[test]
fn startup_renders_before_the_initial_tree_snapshot_is_ready() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("plain.txt"), "hello\n").unwrap();

    let mut app = App::new(directory.path().to_path_buf()).unwrap();
    app.set_tree_side(TreeSide::Left);
    app.set_tree_hidden(false);
    assert!(app.is_initial_loading());
    assert!(app.is_refreshing());
    assert!(app.all_entries.is_empty());

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("loading workspace"));
    assert!(rendered.contains("Scanning files"));
    assert!(rendered.contains("Loading workspace"));

    settle(&mut app);
    assert!(!app.is_initial_loading());
    assert!(
        app.all_entries
            .iter()
            .any(|entry| entry.relative == Path::new("plain.txt"))
    );
}

#[test]
fn preview_folding_renders_markers_and_find_reveals_hidden_body() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("fold.rs"),
        "fn folded() {\n    let hidden_needle = 1;\n    println!(\"{}\", hidden_needle);\n}\n",
    )
    .unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    app.handle_key(key(KeyCode::Char('l')));
    app.handle_key(modified_key(KeyCode::Char('{'), KeyModifiers::SHIFT));

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains('▸'));
    assert!(rendered.contains("lines"));
    assert!(!rendered.contains("hidden_needle"));

    let marker_index = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .position(|cell| cell.symbol() == "▸")
        .unwrap();
    let marker_column = u16::try_from(marker_index % 100).unwrap();
    let marker_row = u16::try_from(marker_index / 100).unwrap();
    app.handle_mouse(mouse_down(marker_column, marker_row.saturating_add(5)));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(
        rendered.contains('▸'),
        "blank EOF rows must not alias the marker"
    );

    app.handle_mouse(mouse_down(marker_column, marker_row));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("hidden_needle"));

    app.handle_key(modified_key(KeyCode::Char('{'), KeyModifiers::SHIFT));

    app.handle_key(modified_key(KeyCode::Char('f'), KeyModifiers::CONTROL));
    for character in "hidden_needle".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("hidden_needle"));
}

#[test]
fn huge_raw_content_scroll_renders_and_navigates_from_the_effective_end() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("plain.txt"), "one\ntwo\nthree\n").unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    app.handle_key(key(KeyCode::Char('l')));
    app.tab_mut().content.scroll = usize::MAX;

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("three"));

    app.handle_key(key(KeyCode::Up));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("two"));
    assert_ne!(app.tab().content.scroll, usize::MAX);
}

#[test]
fn provisional_repository_scan_does_not_flash_partial_in_git_changes() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("one/two/three")).unwrap();

    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(!rendered.contains("PARTIAL"));
    assert!(!rendered.contains("[partial]"));

    app.set_tree_scope(TreeScope::GitChanges);
    assert!(app.is_refreshing());
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(!rendered.contains("PARTIAL"));
    assert!(!rendered.contains("[partial]"));

    settle(&mut app);
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(!rendered.contains("PARTIAL"));
    assert!(!rendered.contains("[partial]"));
}

#[test]
fn every_workspace_starts_with_two_levels_and_loads_deeper_directories_on_expand() {
    let parent = tempfile::tempdir().unwrap();
    let workspace = parent.path().join("arbitrary-workspace");
    fs::create_dir_all(workspace.join("one/two/child")).unwrap();
    fs::write(workspace.join("one/two/deep.txt"), "deep\n").unwrap();
    fs::write(workspace.join("one/two/child/nested.txt"), "nested\n").unwrap();

    let mut app = ready_app(workspace).unwrap();
    let initial_paths: Vec<_> = app
        .all_entries
        .iter()
        .map(|entry| entry.relative.clone())
        .collect();
    assert!(initial_paths.contains(&PathBuf::from("one/two")));
    // Directories default to collapsed; expanding "one" reveals "one/two".
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(visible_paths(&app).contains(&PathBuf::from("one")));
    assert!(visible_paths(&app).contains(&PathBuf::from("one/two")));
    // Deeper content is not loaded until the directory is expanded.
    assert!(!initial_paths.contains(&PathBuf::from("one/two/deep.txt")));

    // Expanding "one/two" loads its children.
    app.handle_key(key(KeyCode::Home));
    app.handle_key(key(KeyCode::Down)); // select "one/two"
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    let expanded_paths: Vec<_> = app
        .all_entries
        .iter()
        .map(|entry| entry.relative.clone())
        .collect();
    assert!(expanded_paths.contains(&PathBuf::from("one/two/deep.txt")));
}

#[test]
fn app_starts_from_nested_path_and_renders_both_panes() {
    let fixture = TestRepo::new();
    fixture.write("src/lib.rs", "pub fn original() {}\n");
    fixture.commit_all("initial");
    fixture.write("src/lib.rs", "pub fn changed() {}\n");
    fixture.write("notes.txt", "untracked\n");

    let mut app = ready_app(fixture.root().join("src")).unwrap();
    assert_eq!(
        app.root.canonicalize().unwrap(),
        fixture.root().join("src").canonicalize().unwrap()
    );
    assert_eq!(app.branch.as_deref(), Some("main"));
    assert_eq!(app.changed_count, 1);
    assert_eq!(app.tree_scope, TreeScope::AllFiles);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("LATTE LENS"));
    assert!(rendered.contains("Files"));
    assert!(rendered.contains("Refresh"));
    assert!(rendered.contains("Preview"));
    assert!(!rendered.contains("1 TREE"));
    assert!(app.ui_regions.tree_body.width < 100);
    assert!(app.ui_regions.content_body.x > app.ui_regions.tree_body.x);

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("lib.rs")));
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+pub fn changed() {}")
    );
}

#[test]
fn quit_keys_confirm_while_ctrl_c_quits_without_a_selection() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("plain.txt"), "hello\n").unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    app.handle_key(key(KeyCode::Char('q')));
    assert!(!app.should_quit());
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert!(format!("{:?}", terminal.backend().buffer()).contains("Press q again"));

    app.handle_key(key(KeyCode::Char('h')));
    app.handle_key(key(KeyCode::Char('q')));
    assert!(
        !app.should_quit(),
        "a non-quit key must disarm confirmation"
    );
    app.handle_key(key(KeyCode::Char('q')));
    assert!(app.should_quit());

    let mut escape_app = ready_app(directory.path().to_path_buf()).unwrap();
    escape_app.handle_key(key(KeyCode::Esc));
    assert!(!escape_app.should_quit());
    escape_app.handle_key(key(KeyCode::Esc));
    assert!(escape_app.should_quit());

    let mut ctrl_c_app = ready_app(directory.path().to_path_buf()).unwrap();
    ctrl_c_app.handle_key(modified_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(ctrl_c_app.should_quit());
}

#[test]
fn partial_scope_is_marked_without_painting_a_background() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("plain.txt"), "hello\n").unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    app.tab_mut().files_mut().truncated = true;

    let backend = TestBackend::new(80, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("1+ · PARTIAL"));
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset)
    );

    app.tree_scope = TreeScope::GitChanges;
    app.git_changes_truncated = true;
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    // The Git changes heading is wider than Files, so the PARTIAL suffix
    // may be clipped in narrow tree panels. The truncated count is the
    // essential indicator.
    assert!(rendered.contains("0+"));
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset)
    );
}

#[test]
fn narrow_repository_layout_clips_labels_and_hitboxes_without_backgrounds() {
    let fixture = TestRepo::new();
    fixture.write(
        "a-very-long-directory-name/a-very-long-file-name.txt",
        "before\n",
    );
    fixture.commit_all("initial");
    fixture.write(
        "a-very-long-directory-name/a-very-long-file-name.txt",
        "after\n",
    );
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    let backend = TestBackend::new(32, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset)
    );
}

#[test]
fn keyboard_switches_tree_scope_without_hiding_right_content() {
    let fixture = TestRepo::new();
    fixture.write("a-clean.txt", "clean\n");
    fixture.write("b-changed.txt", "before\n");
    fixture.commit_all("initial");
    fixture.write("b-changed.txt", "after\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-clean.txt"))
    );
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    app.handle_key(key(KeyCode::Char('l')));
    assert_eq!(app.focused_pane, FocusPane::Content);

    // Opening a Review tab switches to the GitChanges projection.
    app.open_tab(TabKind::Review);
    settle(&mut app);
    assert_eq!(app.tree_scope, TreeScope::GitChanges);
    assert_eq!(app.focused_pane, FocusPane::Content);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("b-changed.txt"))
    );
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
    assert!(app.tab().content.lines.iter().any(|line| line == "+after"));

    // Tab cycles back to the Files tab. Each tab keeps its own selection.
    app.handle_key(key(KeyCode::Tab));
    settle(&mut app);
    assert_eq!(app.tree_scope, TreeScope::AllFiles);
    assert_eq!(app.focused_pane, FocusPane::Content);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-clean.txt"))
    );
    assert_eq!(app.tab().content.mode, ContentMode::Preview);

    // BackTab cycles forward to the Review tab.
    app.handle_key(key(KeyCode::BackTab));
    settle(&mut app);
    assert_eq!(app.tree_scope, TreeScope::GitChanges);
    assert_eq!(app.focused_pane, FocusPane::Content);
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    app.handle_key(key(KeyCode::Char('d')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
    assert_eq!(app.focused_pane, FocusPane::Content);
}

#[test]
fn visible_rows_keep_raw_datasets_canonical_and_apply_scope_defaults() {
    let fixture = TestRepo::new();
    fixture.write("docs/clean.md", "clean\n");
    fixture.write("src/nested/changed.rs", "before\n");
    fixture.commit_all("initial");
    fixture.write("src/nested/changed.rs", "after\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // The scan stays within the first two levels; depth-2 directories are
    // present but their children are not loaded until expanded.
    let raw_all_paths: Vec<_> = app
        .all_entries
        .iter()
        .map(|entry| entry.relative.clone())
        .collect();
    assert!(raw_all_paths.contains(&PathBuf::from("docs/clean.md")));
    assert!(raw_all_paths.contains(&PathBuf::from("src/nested")));
    assert!(!raw_all_paths.contains(&PathBuf::from("src/nested/changed.rs")));
    assert!(
        app.all_entries
            .iter()
            .find(|entry| entry.relative == Path::new("src/nested"))
            .is_some_and(|entry| entry.contains_changes)
    );
    // All directories default to collapsed; only top-level entries are visible.
    assert_eq!(
        visible_paths(&app),
        [PathBuf::from("docs"), PathBuf::from("src"),]
    );

    // Expanding "docs" and "src" reveals their children.
    app.handle_key(key(KeyCode::Home));
    app.handle_key(key(KeyCode::Enter)); // expand docs
    settle(&mut app);
    app.handle_key(key(KeyCode::Down)); // docs → docs/clean.md
    app.handle_key(key(KeyCode::Down)); // docs/clean.md → src
    app.handle_key(key(KeyCode::Enter)); // expand src
    settle(&mut app);
    assert_eq!(
        visible_paths(&app),
        [
            PathBuf::from("docs"),
            PathBuf::from("docs/clean.md"),
            PathBuf::from("src"),
            PathBuf::from("src/nested"),
        ]
    );

    // Expanding the depth-2 directory loads its children.
    app.handle_key(key(KeyCode::Home));
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Down)); // docs → docs/clean.md → src → src/nested
    }
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(
        visible_paths(&app),
        [
            PathBuf::from("docs"),
            PathBuf::from("docs/clean.md"),
            PathBuf::from("src"),
            PathBuf::from("src/nested"),
            PathBuf::from("src/nested/changed.rs"),
        ]
    );

    // Collapsing one parent hides its descendants; the other branches stay
    // visible.
    app.handle_key(key(KeyCode::Home));
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(
        visible_paths(&app),
        [
            PathBuf::from("docs"),
            PathBuf::from("src"),
            PathBuf::from("src/nested"),
            PathBuf::from("src/nested/changed.rs"),
        ]
    );

    app.set_tree_scope(TreeScope::GitChanges);
    // Git Changes starts with every required changed ancestor expanded.
    let changed_paths = visible_paths(&app);
    assert_eq!(
        changed_paths,
        [
            PathBuf::from("src"),
            PathBuf::from("src/nested"),
            PathBuf::from("src/nested/changed.rs"),
        ]
    );
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
}

#[test]
fn enter_toggles_directories_and_previews_files_in_lens() {
    let fixture = TestRepo::new();
    fixture.write("src/file.txt", "fixture\n");
    fixture.write("top.txt", "top\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Directories default to collapsed, so the workspace opens with only
    // top-level entries visible and Enter first expands the directory.
    assert_eq!(
        visible_paths(&app),
        [PathBuf::from("src"), PathBuf::from("top.txt"),]
    );
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("src")));

    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.focused_pane, FocusPane::Tree);
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("src")));
    assert_eq!(
        visible_paths(&app),
        [
            PathBuf::from("src"),
            PathBuf::from("src/file.txt"),
            PathBuf::from("top.txt"),
        ]
    );
    // Directories no longer show an info preview (VS Code-style): the content
    // pane keeps its minimal hint when no file is open.
    assert_eq!(
        app.tab().content.lines,
        ["Select a file to preview its contents."]
    );

    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.focused_pane, FocusPane::Tree);
    assert_eq!(
        visible_paths(&app),
        [PathBuf::from("src"), PathBuf::from("top.txt"),]
    );

    // Re-expand so the file row is reachable.
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(
        visible_paths(&app),
        [
            PathBuf::from("src"),
            PathBuf::from("src/file.txt"),
            PathBuf::from("top.txt"),
        ]
    );

    app.handle_key(key(KeyCode::Down));
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/file.txt"))
    );
    let rows_before_file_enter = visible_paths(&app);

    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(app.focused_pane, FocusPane::Tree);
    assert_eq!(visible_paths(&app), rows_before_file_enter);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/file.txt"))
    );
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.lines, ["fixture"]);
    assert!(!app.is_external_open_loading());
}

#[test]
fn single_click_toggles_directories_and_double_click_previews_files() {
    let fixture = TestRepo::new();
    fixture.write("src/file.txt", "fixture\n");
    fixture.write("top.txt", "top\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let tree_x = app.ui_regions.tree_inner.x;
    let tree_y = app.ui_regions.tree_inner.y;
    // Directories default to collapsed; single click expands it (VS Code-style).
    app.handle_mouse(mouse_down(tree_x, tree_y));
    assert_eq!(app.focused_pane, FocusPane::Tree);
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("src")));
    assert_eq!(
        visible_paths(&app),
        [
            PathBuf::from("src"),
            PathBuf::from("src/file.txt"),
            PathBuf::from("top.txt"),
        ]
    );

    // Single click again collapses it.
    app.handle_mouse(mouse_down(tree_x, tree_y));
    assert_eq!(
        visible_paths(&app),
        [PathBuf::from("src"), PathBuf::from("top.txt")]
    );

    // Re-expand so the file row is reachable for the double-click preview.
    app.handle_mouse(mouse_down(tree_x, tree_y));
    assert_eq!(
        visible_paths(&app),
        [
            PathBuf::from("src"),
            PathBuf::from("src/file.txt"),
            PathBuf::from("top.txt"),
        ]
    );

    // Double-click on a file row previews it.
    let rows_before_file_click = visible_paths(&app);
    app.handle_mouse(mouse_down(tree_x, tree_y + 1));
    app.handle_mouse(mouse_down(tree_x, tree_y + 1));
    settle(&mut app);

    assert_eq!(app.focused_pane, FocusPane::Tree);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/file.txt"))
    );
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.lines, ["fixture"]);
    assert_eq!(visible_paths(&app), rows_before_file_click);
    assert!(!app.is_external_open_loading());
}

#[test]
fn single_click_toggles_git_changes_containers() {
    let fixture = TestRepo::new();
    fixture.write("src/file.txt", "before\n");
    fixture.commit_all("initial");
    fixture.write("src/file.txt", "after\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(
        visible_paths(&app),
        [PathBuf::from("src"), PathBuf::from("src/file.txt")]
    );

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let tree_x = app.ui_regions.tree_inner.x;
    let tree_y = app.ui_regions.tree_inner.y;

    // "src" directory sits below the repository row.
    let directory_row = tree_y + 1;
    // Single click toggles (VS Code-style).
    app.handle_mouse(mouse_down(tree_x, directory_row));
    assert_eq!(visible_paths(&app), [PathBuf::from("src")]);
    // Single click again toggles back.
    app.handle_mouse(mouse_down(tree_x, directory_row));
    assert_eq!(
        visible_paths(&app),
        [PathBuf::from("src"), PathBuf::from("src/file.txt")]
    );
}

#[test]
fn mouse_move_highlights_hovered_tree_row() {
    let fixture = TestRepo::new();
    fixture.write("src/file.txt", "fixture\n");
    fixture.write("top.txt", "top\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let tree_x = app.ui_regions.tree_inner.x;
    let tree_y = app.ui_regions.tree_inner.y;

    // No hover before any mouse movement.
    assert_eq!(app.tree_hover_row(), None);

    // Moving over a tree row highlights it.
    app.handle_mouse(mouse(MouseEventKind::Moved, tree_x, tree_y));
    assert_eq!(app.tree_hover_row(), Some(0));
    app.handle_mouse(mouse(MouseEventKind::Moved, tree_x, tree_y + 1));
    assert_eq!(app.tree_hover_row(), Some(1));

    // Moving outside the tree clears the hover.
    app.handle_mouse(mouse(MouseEventKind::Moved, tree_x, tree_y - 1));
    assert_eq!(app.tree_hover_row(), None);

    // Hover over the last row, then hide the tree: hover must not render.
    app.handle_mouse(mouse(MouseEventKind::Moved, tree_x, tree_y + 1));
    assert_eq!(app.tree_hover_row(), Some(1));
    app.set_tree_hidden(true);
    assert_eq!(app.tree_hover_row(), None);
}

#[test]
fn tree_type_ahead_jumps_to_matching_entry() {
    let fixture = TestRepo::new();
    fixture.write("alpha/file.txt", "a\n");
    fixture.write("beta/file.txt", "b\n");
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    // Collapse "src" so the visible rows are: alpha, beta, src, top-level files.
    // Actually with the fixture above, visible top-level entries are
    // alpha/, beta/, src/ (directories sort first). Type "b" → beta.
    app.handle_key(key(KeyCode::Char('b')));
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("beta")));
    assert_eq!(app.tree_type_ahead_prefix(), Some("b"));

    // Typing more characters narrows the prefix; "be" still matches beta.
    app.handle_key(key(KeyCode::Char('e')));
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("beta")));

    // Backspace drops the last character and re-applies the remaining prefix.
    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("beta")));
    assert_eq!(app.tree_type_ahead_prefix(), Some("b"));

    // A character with no match keeps the prefix but does not move.
    app.handle_key(key(KeyCode::Char('z')));
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("beta")));
    assert_eq!(app.tree_type_ahead_prefix(), Some("bz"));

    // Navigation keys (j/k/g) reset the type-ahead buffer.
    app.handle_key(key(KeyCode::Char('j')));
    assert_eq!(app.tree_type_ahead_prefix(), None);
}

#[test]
fn breadcrumbs_show_selected_path_and_click_navigates_to_parent() {
    let fixture = TestRepo::new();
    fixture.write("src/nested/main.rs", "fn main() {}\n");
    fixture.write("top.txt", "top\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Navigate to src/nested/main.rs. "src" defaults to collapsed, so
    // expand it first; "src/nested" is then visible but collapsed.
    app.handle_key(key(KeyCode::Home));
    app.handle_key(key(KeyCode::Enter)); // expand src
    settle(&mut app);
    app.handle_key(key(KeyCode::Down)); // src → src/nested
    app.handle_key(key(KeyCode::Enter)); // expand src/nested (loads main.rs)
    settle(&mut app);
    app.handle_key(key(KeyCode::Down)); // src/nested → src/nested/main.rs
    app.handle_key(key(KeyCode::Enter)); // preview main.rs
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/nested/main.rs"))
    );

    // Breadcrumbs reflect the full path.
    let breadcrumbs = app.selected_breadcrumbs();
    assert_eq!(
        breadcrumbs
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["src", "nested", "main.rs"]
    );

    // Draw to populate breadcrumb rects, then click the "src" segment.
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert!(!app.content_breadcrumb_rects().is_empty());

    // The first breadcrumb segment is "src" — click it.
    let (_, rect) = &app.content_breadcrumb_rects()[0];
    app.handle_mouse(mouse_down(rect.x, rect.y));
    // The tree should now have "src" selected.
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("src")));
    assert_eq!(app.focused_pane, FocusPane::Tree);
}

#[test]
fn right_click_opens_context_menu_and_actions_execute() {
    let fixture = TestRepo::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.write("top.txt", "top\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let tree_x = app.ui_regions.tree_inner.x;
    let tree_y = app.ui_regions.tree_inner.y;

    // Right-click on the "src" directory row opens the context menu.
    app.handle_mouse(mouse_right_down(tree_x, tree_y));
    assert!(app.tree_context_menu.is_some());
    let menu = app.tree_context_menu.as_ref().unwrap();
    assert_eq!(menu.row, 0);
    assert_eq!(menu.selected, 0);

    // The menu for a directory starts with ToggleExpand.
    let actions = TreeContextMenu::actions_for(&app, 0);
    assert_eq!(actions[0], TreeContextAction::ToggleExpand);

    // Down arrow navigates, Enter executes the first action (toggle expand).
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.tree_context_menu.as_ref().unwrap().selected, 1);
    // Navigate back to the first item.
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.tree_context_menu.as_ref().unwrap().selected, 0);

    // Enter on ToggleExpand expands the directory (default is collapsed)
    // and closes the menu.
    let before = visible_paths(&app);
    app.handle_key(key(KeyCode::Enter));
    assert!(app.tree_context_menu.is_none());
    assert!(visible_paths(&app).len() > before.len());
    assert!(visible_paths(&app).contains(&PathBuf::from("src/main.rs")));

    // Right-click on a file row shows Preview as the first action.
    // src is now expanded, so the file row is directly below.
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    // Find the file row (src/main.rs).
    let file_row = tree_y + 1; // src is row 0, src/main.rs is row 1
    app.handle_mouse(mouse_right_down(tree_x, file_row));
    let actions = TreeContextMenu::actions_for(&app, 1);
    assert_eq!(actions[0], TreeContextAction::Preview);

    // Esc closes the menu without executing.
    app.handle_key(key(KeyCode::Esc));
    assert!(app.tree_context_menu.is_none());
}

#[test]
fn context_menu_side_border_click_dismisses_without_executing() {
    let fixture = TestRepo::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.write("top.txt", "top\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let tree_x = app.ui_regions.tree_inner.x;
    let tree_y = app.ui_regions.tree_inner.y;

    // Right-click on the "src" directory row opens the context menu.
    app.handle_mouse(mouse_right_down(tree_x, tree_y));
    assert!(app.tree_context_menu.is_some());
    let before = visible_paths(&app);

    // Get the menu rect and click its left border (first column, item row).
    let menu_rect = app
        .tree_context_menu_rect()
        .expect("menu rect must exist while open");
    app.handle_mouse(mouse_down(menu_rect.x, menu_rect.y + 1));
    // The menu should be dismissed.
    assert!(app.tree_context_menu.is_none());
    // No action should have been executed (directory not expanded).
    assert_eq!(
        visible_paths(&app),
        before,
        "side-border click must dismiss without executing an action"
    );
}

#[test]
fn context_menu_open_external_targets_clicked_row_not_content_pane() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "a\n");
    fixture.write("b.txt", "b\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let tree_x = app.ui_regions.tree_inner.x;
    let tree_y = app.ui_regions.tree_inner.y;

    // Preview a.txt (row 0) so Content has a source_target and is focused.
    app.handle_mouse(mouse_down(tree_x, tree_y));
    settle(&mut app);
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('l'))); // focus Content
    assert_eq!(app.focused_pane, FocusPane::Content);
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("a.txt")));

    // Right-click on b.txt (row 1) and choose OpenExternal.
    app.handle_mouse(mouse_right_down(tree_x, tree_y + 1));
    assert!(app.tree_context_menu.is_some());
    let actions = TreeContextMenu::actions_for(&app, 1);
    let open_external_index = actions
        .iter()
        .position(|a| *a == TreeContextAction::OpenExternal)
        .expect("file row must offer OpenExternal");
    for _ in 0..open_external_index {
        app.handle_key(key(KeyCode::Down));
    }
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);

    // The context menu action must have switched focus to the Tree and
    // selected b.txt (the right-clicked row), so that
    // current_external_open_target resolves to b.txt — not a.txt from
    // the Content pane's preview.
    assert_eq!(app.focused_pane, FocusPane::Tree);
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("b.txt")));
    // The external open request was triggered (status is set, even though
    // the test harness disables the actual desktop launch).
    assert!(app.external_open_status_message().is_some());
}

#[test]
fn breadcrumbs_not_clickable_in_git_changes_scope() {
    let fixture = TestRepo::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.commit_all("initial");
    fixture.write("src/main.rs", "fn changed() {}\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    // Switch to GitChanges; the changed file becomes selected.
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert!(app.selected_relative_path().is_some());

    // Draw to populate breadcrumb rects.
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    // Breadcrumbs are shown as path text but must not be clickable in
    // GitChanges (select_relative_path only supports AllFiles).
    assert!(
        app.content_breadcrumb_rects().is_empty(),
        "GitChanges breadcrumbs must not register clickable rects"
    );
}

#[test]
fn content_scrollbar_appears_when_content_overflows() {
    let fixture = TestRepo::new();
    // Write a file with enough lines to overflow the 20-row viewport.
    let long_content = (0..50)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    fixture.write("long.txt", &long_content);
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    // Select and preview the file.
    app.handle_key(key(KeyCode::Char('l'))); // focus content? no, type-ahead
    // Use type-ahead to select long.txt, then Enter to preview.
    app.handle_key(key(KeyCode::Enter)); // first entry is long.txt? No, it's a file.
    // Actually, the only entry is long.txt at the root. Select it.
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    // The content area should show a scrollbar on its right edge.
    let content = app.ui_regions.content_inner;
    let track_x = content.x + content.width - 1;
    let buffer = terminal.backend().buffer();
    let mut has_thumb = false;
    let mut has_track = false;
    for y in content.y..content.y + content.height {
        let symbol = buffer[(track_x, y)].symbol();
        if symbol == "┃" {
            has_thumb = true;
        }
        if symbol == "│" {
            has_track = true;
        }
    }
    assert!(has_thumb, "scrollbar thumb should be visible");
    assert!(has_track, "scrollbar track should be visible");

    // Scroll down and verify the thumb moves.
    let thumb_y_before = (content.y..content.y + content.height)
        .find(|&y| buffer[(track_x, y)].symbol() == "┃")
        .unwrap();
    app.handle_key(key(KeyCode::PageDown));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let buffer = terminal.backend().buffer();
    let thumb_y_after = (content.y..content.y + content.height)
        .find(|&y| buffer[(track_x, y)].symbol() == "┃")
        .unwrap();
    assert!(
        thumb_y_after > thumb_y_before,
        "thumb should move down after PageDown"
    );
}

#[test]
fn refresh_preserves_scope_choices_and_defaults_new_directories() {
    let fixture = TestRepo::new();
    fixture.write("alpha/old.txt", "before\n");
    fixture.commit_all("initial");
    fixture.write("alpha/old.txt", "after\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // All Files keeps an explicit expansion through refresh, while a new
    // directory defaults to collapsed.
    app.handle_key(key(KeyCode::Enter)); // expand alpha (default collapsed)
    fixture.write("beta/new.txt", "new\n");
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('h'))); // back to Tree for navigation
    let all_after_refresh = visible_paths(&app);
    assert!(all_after_refresh.contains(&PathBuf::from("alpha/old.txt")));
    assert!(all_after_refresh.contains(&PathBuf::from("beta")));
    assert!(!all_after_refresh.contains(&PathBuf::from("beta/new.txt")));

    // Git Changes starts expanded, retains a deliberate collapse, and opens a
    // newly discovered changed directory by default.
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    app.handle_key(key(KeyCode::Home));
    assert!(app.selected_git_row().is_some_and(|row| row.is_container()));
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("alpha")));
    app.handle_key(key(KeyCode::Enter));
    fixture.write("gamma/new.txt", "new\n");
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    let changed_after_refresh = visible_paths(&app);
    assert!(changed_after_refresh.contains(&PathBuf::from("alpha")));
    assert!(!changed_after_refresh.contains(&PathBuf::from("alpha/old.txt")));
    assert!(changed_after_refresh.contains(&PathBuf::from("beta/new.txt")));
    assert!(changed_after_refresh.contains(&PathBuf::from("gamma/new.txt")));
}

#[test]
fn saved_selection_survives_parent_removal_and_rediscover() {
    let fixture = TestRepo::new();
    fixture.write("tracked.txt", "tracked\n");
    fixture.commit_all("initial");
    fixture.write("src/child.txt", "untracked\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Directories default to collapsed; expand "src" to reach the child.
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    app.handle_key(key(KeyCode::Down));
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/child.txt"))
    );

    // Keep All Files' child selection saved while refreshes in the other scope
    // remove and later rediscover the parent. Rediscovery uses the All Files
    // default (collapsed), so expand "src" again to restore the saved
    // selection visibility.
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    fs::remove_dir_all(fixture.root().join("src")).unwrap();
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    fixture.write("src/child.txt", "returned\n");
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    app.set_tree_scope(TreeScope::AllFiles);
    settle(&mut app);
    app.handle_key(key(KeyCode::Enter)); // expand src (default collapsed)
    settle(&mut app);
    app.handle_key(key(KeyCode::Down)); // src → src/child.txt

    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/child.txt"))
    );
    assert!(app.tab().tree_state.offset() < app.visible_entries().len());
    assert!(visible_paths(&app).contains(&PathBuf::from("src/child.txt")));
}

#[test]
fn scope_switch_tracks_changed_files_and_preserves_the_git_fallback() {
    let fixture = TestRepo::new();
    fixture.write("a-changed.txt", "before a\n");
    fixture.write("b-clean.txt", "clean\n");
    fixture.write("c-changed.txt", "before c\n");
    fixture.commit_all("initial");
    fixture.write("a-changed.txt", "after a\n");
    fixture.write("c-changed.txt", "after c\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-changed.txt"))
    );
    app.handle_key(key(KeyCode::Down));
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("c-changed.txt"))
    );

    // A selected changed file follows the scope switch back to Files.
    app.set_tree_scope(TreeScope::AllFiles);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("c-changed.txt"))
    );

    // A clean Files selection must leave Git Changes on its prior choice.
    app.handle_key(key(KeyCode::Up));
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("b-clean.txt"))
    );
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("c-changed.txt"))
    );

    // The refreshed status is authoritative. If the Files candidate looked
    // changed in the old snapshot but is now clean, retain the prior Git row.
    app.set_tree_scope(TreeScope::AllFiles);
    app.handle_key(key(KeyCode::Up));
    app.handle_key(key(KeyCode::Up));
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-changed.txt"))
    );
    fixture.write("a-changed.txt", "before a\n");
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("c-changed.txt"))
    );

    // If that saved Git choice becomes clean too, keep the established
    // changed-file-first fallback instead of following the clean Files row.
    app.set_tree_scope(TreeScope::AllFiles);
    fixture.write("a-changed.txt", "after a\n");
    fixture.write("c-changed.txt", "before c\n");
    app.handle_key(key(KeyCode::Up));
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("b-clean.txt"))
    );
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-changed.txt"))
    );
}

#[test]
fn scope_switch_reveals_a_nested_changed_file_in_both_trees() {
    let fixture = TestRepo::new();
    fixture.write("src/changed.txt", "before\n");
    fixture.commit_all("initial");
    fixture.write("src/changed.txt", "after\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Files starts with `src` collapsed. Git Changes selects the nested file;
    // returning to Files must expand the path and select the file itself.
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/changed.txt"))
    );
    app.set_tree_scope(TreeScope::AllFiles);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/changed.txt"))
    );
    assert!(visible_paths(&app).contains(&PathBuf::from("src/changed.txt")));

    // Preserve a deliberate Git-tree collapse until the Files selection asks
    // to reveal that changed file again.
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("src")));
    app.handle_key(key(KeyCode::Enter));
    assert!(!visible_paths(&app).contains(&PathBuf::from("src/changed.txt")));
    app.set_tree_scope(TreeScope::AllFiles);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/changed.txt"))
    );
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/changed.txt"))
    );
    assert!(visible_paths(&app).contains(&PathBuf::from("src/changed.txt")));
}

#[test]
fn scope_switch_keeps_same_named_changes_in_nested_repositories_isolated() {
    let fixture = TestRepo::new();
    fixture.write("src/shared.txt", "root before\n");
    fixture.commit_all("root initial");
    fixture.write("src/shared.txt", "root after\n");

    let nested = fixture.root().join("nested");
    init_repo(&nested);
    write_file(&nested, "src/shared.txt", "nested before\n");
    git(&nested, &["add", "--all"]);
    git(&nested, &["commit", "--quiet", "-m", "nested initial"]);
    write_file(&nested, "src/shared.txt", "nested after\n");
    let nested_root = nested.canonicalize().unwrap();

    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    let nested_change_index = app
        .visible_git_rows()
        .iter()
        .position(|row| {
            matches!(
                &row.kind,
                GitRowKind::Change(change) if change.path.repo_id.path() == nested_root
            )
        })
        .expect("nested repository change row");
    app.tab_mut().tree_state.select(Some(nested_change_index));

    app.set_tree_scope(TreeScope::AllFiles);
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("nested/src/shared.txt"))
    );

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert!(matches!(
        app.selected_git_row().map(|row| &row.kind),
        Some(GitRowKind::Change(change)) if change.path.repo_id.path() == nested_root
    ));
}

#[test]
fn entering_git_changes_refreshes_and_excludes_clean_files() {
    let fixture = TestRepo::new();
    fixture.write("a-clean.txt", "clean\n");
    fixture.write("b-also-clean.txt", "clean\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Simulate an agent changing the worktree after Latte Lens has started.
    fixture.write("z-new-change.txt", "new\n");
    app.open_tab(TabKind::Review);
    settle(&mut app);

    assert_eq!(app.tree_scope, TreeScope::GitChanges);
    assert_eq!(app.changed_count, 1);
    let changed_paths: Vec<_> = app
        .visible_entries()
        .iter()
        .map(|entry| entry.relative.clone())
        .collect();
    assert_eq!(changed_paths, [PathBuf::from("z-new-change.txt")]);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("z-new-change.txt"))
    );
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
}

#[test]
fn clean_root_repository_is_a_selectable_empty_git_changes_node() {
    let fixture = TestRepo::new();
    fixture.write("tracked.txt", "clean\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    assert_eq!(app.total_repository_count, 1);
    assert_eq!(app.dirty_repository_count, 0);
    assert_eq!(app.changed_count, 0);
    assert_eq!(app.visible_git_rows().len(), 1);
    let row = app.selected_git_row().expect("clean repository selection");
    assert!(matches!(
        row.kind,
        GitRowKind::Repository {
            change_count: 0,
            ..
        }
    ));
    let repository_name = fixture
        .root()
        .file_name()
        .expect("fixture repository name")
        .to_string_lossy();
    assert_eq!(row.label, repository_name);
    assert_ne!(row.label, ".");
    assert!(row.detail.contains("clean"));
    assert!(!row.detail.contains("files"));
    assert_eq!(app.tab().content.mode, ContentMode::Info);
    assert!(app.tab().content.lines[0].contains("0 changed files"));

    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.visible_git_rows().len(), 1);
    assert!(app.selected_git_row().is_some());
    assert!(app.last_error.is_none());
}

#[test]
fn non_git_workspace_lists_clean_and_dirty_descendant_repositories() {
    let workspace = tempfile::tempdir().unwrap();
    let clean = workspace.path().join("clean");
    let dirty = workspace.path().join("dirty");
    for root in [&clean, &dirty] {
        init_repo(root);
        write_file(root, "tracked.txt", "before\n");
        git(root, &["add", "--all"]);
        git(root, &["commit", "--quiet", "-m", "initial"]);
    }
    write_file(&dirty, "tracked.txt", "after\n");

    let mut app = ready_app(workspace.path().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    assert_eq!(app.total_repository_count, 2);
    assert_eq!(app.dirty_repository_count, 1);
    assert_eq!(app.changed_count, 1);
    let repositories: Vec<_> = app
        .visible_git_rows()
        .iter()
        .filter_map(|row| match row.kind {
            GitRowKind::Repository { change_count, .. } => {
                Some((row.label.as_str(), change_count, row.detail.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(repositories.len(), 2);
    assert!(repositories.iter().any(|(label, count, detail)| {
        *label == "clean" && *count == 0 && detail.contains("clean")
    }));
    assert!(
        repositories
            .iter()
            .any(|(label, count, _)| *label == "dirty" && *count == 1)
    );
    assert_eq!(
        app.visible_git_rows()
            .iter()
            .filter(|row| matches!(row.kind, GitRowKind::Change(_)))
            .count(),
        1
    );

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    for (label, should_be_dirty) in [("clean", false), ("dirty", true)] {
        let index = app
            .visible_git_rows()
            .iter()
            .position(|row| row.label == label && matches!(row.kind, GitRowKind::Repository { .. }))
            .unwrap();
        let row_y = app.ui_regions.tree_inner.y + u16::try_from(index).unwrap();
        let marker = (app.ui_regions.tree_inner.x..app.ui_regions.tree_inner.right())
            .filter_map(|x| terminal.backend().buffer().cell((x, row_y)))
            .find(|cell| cell.symbol() == "•");
        if should_be_dirty {
            let marker = marker.expect("dirty repository marker");
            assert_eq!(marker.fg, Color::Rgb(208, 154, 105));
        } else {
            assert!(marker.is_none(), "clean repository must stay quiet");
        }
    }
}

#[test]
fn recursive_clean_submodules_are_separate_empty_repository_nodes() {
    let sources = tempfile::tempdir().unwrap();
    let grand_source = sources.path().join("grand-source");
    init_repo(&grand_source);
    write_file(&grand_source, "grand.txt", "grand\n");
    git(&grand_source, &["add", "--all"]);
    git(&grand_source, &["commit", "--quiet", "-m", "grand initial"]);

    let child_source = sources.path().join("child-source");
    init_repo(&child_source);
    write_file(&child_source, "child.txt", "child\n");
    git(&child_source, &["add", "--all"]);
    git(&child_source, &["commit", "--quiet", "-m", "child initial"]);
    git_with_path(
        &child_source,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
        ],
        &grand_source,
        &["nested/grand"],
    );
    git(&child_source, &["add", "--all"]);
    git(
        &child_source,
        &["commit", "--quiet", "-m", "add nested submodule"],
    );

    let parent = TestRepo::new();
    git_with_path(
        parent.root(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
        ],
        &child_source,
        &["modules/child"],
    );
    parent.commit_all("add child");
    git(
        parent.root(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--recursive",
            "--quiet",
        ],
    );

    let mut app = ready_app(parent.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    assert_eq!(app.total_repository_count, 3);
    assert_eq!(app.dirty_repository_count, 0);
    assert_eq!(app.changed_count, 0);
    let repositories: Vec<_> = app
        .visible_git_rows()
        .iter()
        .filter(|row| matches!(row.kind, GitRowKind::Repository { .. }))
        .map(|row| (row.depth, row.label.as_str(), row.detail.as_str()))
        .collect();
    assert_eq!(
        repositories
            .iter()
            .map(|(_, label, _)| *label)
            .collect::<Vec<_>>(),
        [".", "modules/child", "modules/child/nested/grand"]
    );
    assert_eq!(
        repositories
            .iter()
            .map(|(depth, _, _)| *depth)
            .collect::<Vec<_>>(),
        [0, 1, 2]
    );
    assert!(
        repositories
            .iter()
            .all(|(_, _, detail)| detail.contains("clean"))
    );
    assert_eq!(app.visible_git_rows().len(), 3);
}

#[test]
fn clean_deinitialized_submodule_stays_visible_without_inflating_dirty_count() {
    let source = tempfile::tempdir().unwrap();
    init_repo(source.path());
    write_file(source.path(), "tracked.txt", "clean\n");
    git(source.path(), &["add", "--all"]);
    git(source.path(), &["commit", "--quiet", "-m", "initial"]);

    let parent = TestRepo::new();
    git_with_path(
        parent.root(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
        ],
        source.path(),
        &["modules/child"],
    );
    parent.commit_all("add child");
    git(
        parent.root(),
        &["submodule", "deinit", "--force", "--", "modules/child"],
    );

    let mut app = ready_app(parent.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    assert_eq!(app.total_repository_count, 2);
    assert_eq!(app.dirty_repository_count, 0);
    assert_eq!(app.changed_count, 0);
    let repositories: Vec<_> = app
        .visible_git_rows()
        .iter()
        .filter_map(|row| match row.kind {
            GitRowKind::Repository {
                kind, change_count, ..
            } => Some((row.label.as_str(), row.detail.as_str(), kind, change_count)),
            _ => None,
        })
        .collect();
    assert_eq!(repositories.len(), 2);
    assert!(repositories.iter().any(|(label, detail, kind, count)| {
        *label == "modules/child"
            && detail.contains("submodule placeholder")
            && detail.contains("uninitialized")
            && detail.contains("clean")
            && *kind == latte_lens::repo_graph::RepoKind::SubmodulePlaceholder
            && *count == 0
    }));
}

#[test]
fn non_git_directory_previews_text_and_has_an_empty_changes_scope() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("plain.txt"), "hello\n").unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();

    assert!(app.repo.is_none());
    assert_eq!(app.changed_count, 0);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert_eq!(app.tab().content.lines, ["hello"]);

    app.set_tree_scope(TreeScope::GitChanges);
    assert!(app.visible_entries().is_empty());
    assert_eq!(app.tab().content.mode, ContentMode::Info);
    assert_eq!(
        app.tab().content.lines,
        ["Workspace is not a Git repository and has no changed descendant repositories."]
    );
}

#[test]
fn git_changes_groups_root_and_nested_repositories_and_routes_same_names_by_owner() {
    let fixture = TestRepo::new();
    fixture.write("same.txt", "root before\n");
    fixture.commit_all("root initial");
    fixture.write("same.txt", "root after\n");

    let nested = fixture.root().join("vendor/nested");
    init_repo(&nested);
    write_file(&nested, "same.txt", "nested before\n");
    git(&nested, &["add", "--all"]);
    git(&nested, &["commit", "--quiet", "-m", "nested initial"]);
    write_file(&nested, "same.txt", "nested after\n");

    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(app.changed_count, 2);

    let repository_labels: Vec<_> = app
        .visible_git_rows()
        .iter()
        .filter(|row| matches!(row.kind, latte_lens::app::GitRowKind::Repository { .. }))
        .map(|row| row.label.clone())
        .collect();
    assert_eq!(repository_labels, [".", "vendor/nested"]);
    let changes: Vec<_> = app
        .visible_git_rows()
        .iter()
        .filter_map(|row| match &row.kind {
            latte_lens::app::GitRowKind::Change(change) => Some(change.path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[0].relative, changes[1].relative);
    assert_ne!(changes[0].repo_id, changes[1].repo_id);
    assert!(
        app.visible_git_rows()
            .iter()
            .any(|row| row.detail.contains("untracked in parent"))
    );

    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+root after")
    );
    app.handle_key(key(KeyCode::Char('n')));
    settle(&mut app);
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+nested after")
    );
    assert!(
        !app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+root after")
    );
    let nested_selection = app
        .selected_git_row()
        .map(|row| row.identity.clone())
        .unwrap();
    fixture.write("another-root-change.txt", "new\n");
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('h'))); // back to Tree for navigation
    assert_eq!(app.changed_count, 3);
    assert_eq!(
        app.selected_git_row().map(|row| &row.identity),
        Some(&nested_selection)
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+nested after")
    );

    let backend = TestBackend::new(100, 22);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset)
    );

    app.handle_key(key(KeyCode::Home));
    assert_eq!(app.visible_git_rows().len(), 5);
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.visible_git_rows().len(), 1);
    assert_eq!(app.changed_count, 3);
    app.handle_mouse(mouse_down(
        app.ui_regions.tree_inner.x + 2,
        app.ui_regions.tree_inner.y,
    ));
    assert_eq!(app.visible_git_rows().len(), 5);
}

#[test]
fn git_changes_sorts_directories_before_files_at_each_level() {
    let fixture = TestRepo::new();
    let paths = [
        "z-root.txt",
        "a-root.txt",
        "z-dir/middle.txt",
        "a-dir/z-child.txt",
        "a-dir/a-child.txt",
        "a-dir/b-dir/inner.txt",
    ];
    for path in paths {
        fixture.write(path, "before\n");
    }
    fixture.commit_all("initial tree order fixture");
    for path in paths {
        fixture.write(path, "after\n");
    }

    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    let rows: Vec<_> = app
        .visible_git_rows()
        .iter()
        .map(|row| (row.depth, row.label.as_str()))
        .collect();
    let repository_name = fixture
        .root()
        .file_name()
        .expect("fixture repository name")
        .to_string_lossy();
    assert_eq!(rows[0], (0, repository_name.as_ref()));
    assert_eq!(
        &rows[1..],
        [
            (2, "a-dir"),
            (3, "b-dir"),
            (4, "inner.txt"),
            (3, "a-child.txt"),
            (3, "z-child.txt"),
            (2, "z-dir"),
            (3, "middle.txt"),
            (2, "a-root.txt"),
            (2, "z-root.txt"),
        ]
    );
}

#[test]
fn same_named_repo_directories_keep_summaries_selection_and_diff_ownership_isolated() {
    let fixture = TestRepo::new();
    fixture.write("src/shared.txt", "root before\n");
    fixture.commit_all("root initial");
    fixture.write("src/shared.txt", "root after\n");

    let nested = fixture.root().join("nested");
    init_repo(&nested);
    write_file(&nested, "src/shared.txt", "nested before\n");
    git(&nested, &["add", "--all"]);
    git(&nested, &["commit", "--quiet", "-m", "nested initial"]);
    write_file(&nested, "src/shared.txt", "nested after\n");

    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    app.handle_key(key(KeyCode::Home));
    app.handle_key(key(KeyCode::Down));
    let root_directory = app
        .selected_git_row()
        .map(|row| row.identity.clone())
        .unwrap();
    assert_eq!(
        app.tab().content.lines[0],
        "1 changed file in this directory."
    );

    // Collapse and reopen only the root repo's `src`, then select the nested
    // repo's independently identified `src` row.
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.visible_git_rows().len(), 5);
    app.handle_key(key(KeyCode::Enter));
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Down));
    }
    let nested_directory = app
        .selected_git_row()
        .map(|row| row.identity.clone())
        .unwrap();
    assert_ne!(root_directory, nested_directory);
    assert_eq!(
        app.tab().content.lines[0],
        "1 changed file in this directory."
    );

    // Refresh selection and directory info by the complete repo+path identity.
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('h'))); // back to Tree for navigation
    assert_eq!(
        app.selected_git_row().map(|row| &row.identity),
        Some(&nested_directory)
    );
    assert_eq!(
        app.tab().content.lines[0],
        "1 changed file in this directory."
    );

    // Nested collapse must not hide the root repo's same-named descendant.
    app.handle_key(key(KeyCode::Enter));
    let visible_changes: Vec<_> = app
        .visible_git_rows()
        .iter()
        .filter_map(|row| match &row.kind {
            latte_lens::app::GitRowKind::Change(change) => Some(change.path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(visible_changes.len(), 1);
    assert!(visible_changes[0].repo_id.path() == fixture.root().canonicalize().unwrap());

    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Down));
    settle(&mut app);
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+nested after")
    );
    assert!(
        !app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+root after")
    );
}

#[test]
fn nonrepo_workspace_keeps_dirty_descendant_repo_and_discovery_warning_visible() {
    let workspace = tempfile::tempdir().unwrap();
    let nested = workspace.path().join("good-repo");
    init_repo(&nested);
    write_file(&nested, "changed.txt", "before\n");
    git(&nested, &["add", "--all"]);
    git(&nested, &["commit", "--quiet", "-m", "initial"]);
    write_file(&nested, "changed.txt", "after\n");
    fs::create_dir_all(workspace.path().join("bad-repo/.git")).unwrap();

    let mut app = ready_app(workspace.path().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    assert_eq!(app.total_repository_count, 1);
    assert_eq!(app.dirty_repository_count, 1);
    assert_eq!(app.changed_count, 1);
    // The invalid marker is a soft warning, not a repository error.
    assert_eq!(app.repository_error_count, 0);
    assert!(
        app.visible_git_rows()
            .iter()
            .any(|row| row.label == "good-repo")
    );
    assert!(
        app.visible_git_rows()
            .iter()
            .any(|row| row.label.contains("[skipped] bad-repo"))
    );
    assert!(app.tab().content.lines.iter().any(|line| line == "+after"));

    let backend = TestBackend::new(100, 18);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("workspace not repo"));
    // A soft warning must not render the red repository-error status line.
    assert!(!rendered.contains("repository error"));
}

#[test]
fn submodule_pointer_internal_change_and_placeholder_are_separate_rows() {
    let source = TestRepo::new();
    source.write("tracked.txt", "source initial\n");
    source.commit_all("source initial");

    let parent = TestRepo::new();
    let output = Command::new("git")
        .args([
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
        ])
        .arg(source.root())
        .arg("child")
        .current_dir(parent.root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "submodule add failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let modules = parent.root().join(".gitmodules");
    let mut module_text = fs::read_to_string(&modules).unwrap();
    module_text.push_str("\n[submodule \"missing\"]\n\tpath = missing\n\turl = ../missing\n");
    fs::write(&modules, module_text).unwrap();
    parent.commit_all("add submodule metadata");

    let child = parent.root().join("child");
    git(&child, &["config", "user.name", "Latte Lens Tests"]);
    git(
        &child,
        &["config", "user.email", "latte-lens@example.invalid"],
    );
    write_file(&child, "tracked.txt", "advanced child\n");
    git(&child, &["add", "--all"]);
    git(&child, &["commit", "--quiet", "-m", "advance child"]);
    write_file(&child, "tracked.txt", "dirty inside child\n");

    let mut app = ready_app(parent.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(app.changed_count, 2);

    assert!(app.visible_git_rows().iter().any(|row| {
        matches!(row.kind, latte_lens::app::GitRowKind::Pointer(_))
            && row.label == "(submodule pointer)"
    }));
    assert!(app.visible_git_rows().iter().any(|row| {
        row.label == "child"
            && row.detail.contains("pointer changed")
            && row.detail.contains("internal modified")
    }));
    assert!(app.visible_git_rows().iter().any(|row| {
        row.label == "missing"
            && row.detail.contains("submodule placeholder")
            && row.detail.contains("uninitialized")
    }));
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line.contains("diff --git a/child b/child"))
    );

    app.handle_key(key(KeyCode::Char('n')));
    settle(&mut app);
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+dirty inside child")
    );
    assert!(
        !app.tab()
            .content
            .lines
            .iter()
            .any(|line| line.contains("a/child b/child"))
    );
}

#[derive(Clone, Copy, Debug)]
enum SubmoduleProjectionState {
    InternalOnly,
    PointerOnly,
    PointerAndInternal,
}

#[test]
fn projected_submodule_change_count_matrix_is_stable_across_collapse_refresh_and_render() {
    for (state, expected_changes, expected_files, expected_pointers) in [
        (SubmoduleProjectionState::InternalOnly, 1, 1, 0),
        (SubmoduleProjectionState::PointerOnly, 1, 0, 1),
        (SubmoduleProjectionState::PointerAndInternal, 2, 1, 1),
    ] {
        let (_parent, mut app) = submodule_projection_fixture(state);

        let file_rows = app
            .visible_git_rows()
            .iter()
            .filter(|row| matches!(row.kind, GitRowKind::Change(_)))
            .count();
        let pointer_rows = app
            .visible_git_rows()
            .iter()
            .filter(|row| matches!(row.kind, GitRowKind::Pointer(_)))
            .count();
        assert_eq!(file_rows, expected_files, "state: {state:?}");
        assert_eq!(pointer_rows, expected_pointers, "state: {state:?}");
        assert_eq!(app.changed_count, expected_changes, "state: {state:?}");
        assert_eq!(app.scope_entry_count(), expected_changes);

        let backend = TestBackend::new(80, 18);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
        let rendered = format!("{:?}", terminal.backend().buffer());
        let expected_label = if expected_changes == 1 {
            "1 change".to_owned()
        } else {
            format!("{expected_changes} changes")
        };
        assert!(rendered.contains(&expected_label), "state: {state:?}");
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .all(|cell| cell.bg == Color::Reset)
        );

        app.handle_key(key(KeyCode::Home));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.visible_git_rows().len(), 1, "state: {state:?}");
        assert_eq!(app.changed_count, expected_changes, "state: {state:?}");
        assert_eq!(app.scope_entry_count(), expected_changes);
        app.handle_key(key(KeyCode::Enter));

        app.handle_key(key(KeyCode::Char('r')));
        settle(&mut app);
        assert_eq!(app.changed_count, expected_changes, "state: {state:?}");
        assert_eq!(app.scope_entry_count(), expected_changes);
    }
}

#[test]
fn app_rejects_files_and_missing_paths() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("file.txt");
    fs::write(&file, "not a directory\n").unwrap();

    assert!(
        ready_app(file)
            .err()
            .expect("file path must fail")
            .to_string()
            .contains("is not a directory")
    );
    assert!(
        ready_app(directory.path().join("missing"))
            .err()
            .expect("missing path must fail")
            .to_string()
            .contains("cannot open")
    );
}

#[test]
fn empty_directory_has_no_selection_and_safe_navigation() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();

    assert!(app.all_entries.is_empty());
    assert!(app.selected_entry().is_none());
    assert_eq!(app.tab().content.lines, ["This directory is empty."]);
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Enter));
    assert!(app.selected_entry().is_none());
    assert_eq!(app.focused_pane, FocusPane::Tree);
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.focused_pane, FocusPane::Tree);
}

#[test]
fn directory_selection_summarizes_nested_changes_and_refresh_preserves_selection() {
    let fixture = TestRepo::new();
    fixture.write("src/lib.rs", "before\n");
    fixture.commit_all("initial");
    fixture.write("src/lib.rs", "after\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("src")));
    // Directories no longer show a change summary; the content pane keeps a
    // minimal hint until a file is opened.
    assert_eq!(
        app.tab().content.lines,
        ["Select a file to preview its contents."]
    );
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("src")));
    assert!(app.last_error.is_none());
}

#[test]
fn refresh_failure_is_captured_for_the_footer() {
    let fixture = TestRepo::new();
    fixture.write("file.txt", "fixture\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    fs::remove_dir_all(fixture.root()).unwrap();

    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    assert!(
        app.last_error
            .as_deref()
            .unwrap()
            .contains("refresh failed")
    );
}

#[test]
fn selecting_a_removed_untracked_file_surfaces_diff_error() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "tracked\n");
    fixture.commit_all("initial");
    fixture.write("z-untracked.txt", "temporary\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.handle_key(key(KeyCode::End));
    fs::remove_file(fixture.root().join("z-untracked.txt")).unwrap();

    app.handle_key(key(KeyCode::Char('d')));
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("z-untracked.txt"))
    );
    assert!(app.tab().content.lines[0].contains("Unable to load diff"));
}

#[test]
fn pane_transfers_and_content_arrows_do_not_change_tree_selection() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "before\n");
    fixture.write("b.txt", "before\n");
    fixture.commit_all("initial");
    fixture.write("b.txt", "after\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(key(KeyCode::Char('j')));
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("b.txt")));
    app.handle_key(key(KeyCode::Char('d')));
    app.handle_key(key(KeyCode::Char('l')));
    assert_eq!(app.focused_pane, FocusPane::Content);
    let selected = app.selected_relative_path();

    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.tab().content.scroll, 1);
    assert_eq!(app.selected_relative_path(), selected);
    assert_eq!(app.focused_pane, FocusPane::Content);
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.tab().content.scroll, 0);
    assert_eq!(app.selected_relative_path(), selected);

    app.handle_key(key(KeyCode::PageDown));
    assert_eq!(app.tab().content.scroll, 12);
    app.handle_key(key(KeyCode::PageUp));
    assert_eq!(app.tab().content.scroll, 0);

    app.handle_key(modified_key(KeyCode::Right, KeyModifiers::SHIFT));
    assert_eq!(app.tab().content.horizontal_scroll, 0);
    app.handle_key(key(KeyCode::Right));
    assert_eq!(app.focused_pane, FocusPane::Content);
    assert_eq!(app.tab().content.horizontal_scroll, 0);
    assert_eq!(app.selected_relative_path(), selected);
    app.handle_key(key(KeyCode::Left));
    assert_eq!(app.focused_pane, FocusPane::Tree);
    assert_eq!(app.tab().content.horizontal_scroll, 0);
    assert_eq!(app.selected_relative_path(), selected);
    app.handle_key(key(KeyCode::Right));
    assert_eq!(app.focused_pane, FocusPane::Content);
    app.handle_key(modified_key(KeyCode::Left, KeyModifiers::SHIFT));
    assert_eq!(app.tab().content.horizontal_scroll, 0);
    assert_eq!(app.selected_relative_path(), selected);

    app.handle_key(key(KeyCode::Char('h')));
    assert_eq!(app.focused_pane, FocusPane::Tree);
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.should_quit());
    app.handle_key(key(KeyCode::Esc));
    assert!(app.should_quit());
}

#[test]
fn error_footer_renders_without_hiding_split_panes() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("plain.txt"), "hello\n").unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    app.last_error = Some("refresh failed: fixture".to_owned());

    let backend = TestBackend::new(80, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("refresh failed: fixture"));
    assert!(rendered.contains("Files"));
    assert!(rendered.contains("Preview"));
}

#[test]
fn refresh_and_content_loading_are_visible_without_blocking_navigation() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "a\n");
    fixture.write("b.txt", "b\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let snapshot = app.all_entries.clone();

    app.handle_key(key(KeyCode::Char('r')));
    app.handle_key(key(KeyCode::Char('h'))); // back to Tree so Down moves selection
    app.handle_key(key(KeyCode::Down));
    assert!(app.is_refreshing());
    assert!(app.is_content_loading());
    assert_eq!(app.all_entries, snapshot);
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("b.txt")));

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("Working"));
    assert!(rendered.contains("LOADING"));
    assert!(rendered.contains("Refreshing workspace"));
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset)
    );

    app.handle_key(key(KeyCode::Esc));
    assert!(!app.should_quit());
    app.handle_key(key(KeyCode::Esc));
    assert!(app.should_quit());
    settle(&mut app);
}

#[test]
fn clean_source_defaults_to_numbered_text_preview() {
    let fixture = TestRepo::new();
    fixture.write("main.rs", "fn main() {\n    println!(\"latte\");\n}\n");
    fixture.commit_all("initial");

    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("Preview"));
    assert!(rendered.contains("1 ▾"));
    assert!(rendered.contains("2 │"));
    assert!(rendered.contains("println!"));
}

#[test]
fn go_tabs_render_as_indentation_but_copy_as_original_tabs() {
    let fixture = TestRepo::new();
    fixture.write(
        "main.go",
        "package main\n\nimport (\n\t\"time\"\n)\n\ntype Item struct {\n\tCreatedAt\ttime.Time\n}\n",
    );
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    let content_x = app.ui_regions.content_inner.x;
    let row_text = |row: u16| -> String {
        (content_x..app.ui_regions.content_inner.right())
            .filter_map(|column| terminal.backend().buffer().cell((column, row)))
            .map(|cell| cell.symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    };
    let import_row = app.ui_regions.content_inner.y + 3;
    let field_row = app.ui_regions.content_inner.y + 7;
    assert!(row_text(import_row).starts_with("4 │     \"time\""));
    assert!(row_text(field_row).starts_with("8 │     CreatedAt   time.Time"));

    let text_x = content_x + 4;
    app.handle_mouse(mouse_down(text_x + 1, import_row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        text_x + 9,
        import_row,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        text_x + 9,
        import_row,
    ));
    assert_eq!(app.selected_preview_text().as_deref(), Some("\t\"time\""));

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert!(
        terminal
            .backend()
            .buffer()
            .cell((text_x + 1, import_row))
            .is_some_and(|cell| cell.modifier.contains(Modifier::REVERSED))
    );
}

#[test]
fn preview_wraps_long_lines_with_one_logical_line_number_and_exact_mouse_copy() {
    let fixture = TestRepo::new();
    fixture.write("long.txt", "abcdefghijklmnopqrstuvwxyz0123456789\nsecond\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(50, 12);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert!(app.tab().content.show_line_numbers);
    assert_eq!(app.ui_regions.content_inner.width, 30);

    let row_text = |row: u16| -> String {
        (app.ui_regions.content_inner.x..app.ui_regions.content_inner.right())
            .filter_map(|column| terminal.backend().buffer().cell((column, row)))
            .map(|cell| cell.symbol())
            .collect()
    };
    let first_row = app.ui_regions.content_inner.y;
    assert_eq!(row_text(first_row), "1 │ abcdefghijklmnopqrstuvwxyz");
    assert!(row_text(first_row + 1).starts_with("  │ 0123456789"));
    assert!(row_text(first_row + 2).starts_with("2 │ second"));

    let text_x = app.ui_regions.content_inner.x + 4;
    app.handle_mouse(mouse_down(text_x + 24, first_row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        text_x + 3,
        first_row + 1,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        text_x + 3,
        first_row + 1,
    ));
    assert_eq!(app.selected_preview_text().as_deref(), Some("yz0123"));

    app.handle_key(key(KeyCode::End));
    assert_eq!(app.tab().content.scroll, 2);
    app.handle_key(modified_key(KeyCode::Right, KeyModifiers::SHIFT));
    assert_eq!(app.tab().content.horizontal_scroll, 0);
}

#[test]
fn git_diff_wraps_long_lines_and_preserves_mouse_copy() {
    let fixture = TestRepo::new();
    fixture.write("long.txt", "before\n");
    fixture.commit_all("initial");
    fixture.write("long.txt", "abcdefghijklmnopqrstuvwxyz0123456789\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    let backend = TestBackend::new(50, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
    assert_eq!(app.ui_regions.content_inner.width, 30);

    let row_text = |row: u16| -> String {
        (app.ui_regions.content_inner.x..app.ui_regions.content_inner.right())
            .filter_map(|column| terminal.backend().buffer().cell((column, row)))
            .map(|cell| cell.symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    };
    let first_row = (app.ui_regions.content_inner.y..app.ui_regions.content_inner.bottom())
        .find(|&row| row_text(row) == "  1 │ +abcdefghijklmnopqrstuvw")
        .expect("long added diff line should start inside the content panel");
    assert_eq!(row_text(first_row + 1), "    │ xyz0123456789");

    let text_x = app.ui_regions.content_inner.x + 6;
    app.handle_mouse(mouse_down(text_x + 1, first_row + 1));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        text_x + 9,
        first_row + 1,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        text_x + 9,
        first_row + 1,
    ));
    assert_eq!(app.selected_content_text().as_deref(), Some("yz0123456"));

    app.handle_key(modified_key(KeyCode::Right, KeyModifiers::SHIFT));
    assert_eq!(app.tab().content.horizontal_scroll, 0);
}

#[test]
fn git_diff_tabs_keep_patch_markers_and_copy_original_tabs() {
    let fixture = TestRepo::new();
    fixture.write("tabbed.txt", "\tbefore\n");
    fixture.commit_all("initial");
    fixture.write("tabbed.txt", "\tafter\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let content_x = app.ui_regions.content_inner.x;
    let row_text = |row: u16| -> String {
        (content_x..app.ui_regions.content_inner.right())
            .filter_map(|column| terminal.backend().buffer().cell((column, row)))
            .map(|cell| cell.symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    };
    let deleted_row = (app.ui_regions.content_inner.y..app.ui_regions.content_inner.bottom())
        .find(|&row| row_text(row).ends_with("-    before"))
        .unwrap();
    let added_row = (app.ui_regions.content_inner.y..app.ui_regions.content_inner.bottom())
        .find(|&row| row_text(row).ends_with("+    after"))
        .unwrap();
    assert!(deleted_row < added_row);

    let text_x = content_x + 6;
    app.handle_mouse(mouse_down(text_x + 2, added_row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        text_x + 9,
        added_row,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        text_x + 9,
        added_row,
    ));
    assert_eq!(app.selected_content_text().as_deref(), Some("\tafter"));
}

#[test]
fn changed_source_defaults_to_diff_but_can_toggle_preview() {
    let fixture = TestRepo::new();
    fixture.write("main.rs", "fn before() {}\n");
    fixture.commit_all("initial");
    fixture.write("main.rs", "fn after() {}\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+fn after() {}")
    );
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.lines, ["fn after() {}"]);
    assert!(app.tab().content.highlights[0].iter().any(|highlight| {
        highlight.kind == HighlightKind::Function
            && app.tab().content.lines[0].get(highlight.range.clone()) == Some("after")
    }));
    app.handle_key(key(KeyCode::Char('d')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
}

#[test]
fn binary_file_explains_how_to_add_a_preview_provider() {
    let fixture = TestRepo::new();
    fixture.write("asset.bin", [b'a', 0, b'b']);
    fixture.commit_all("initial");

    let app = ready_app(fixture.root().to_path_buf()).unwrap();
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert!(app.tab().content.provider.is_none());
    assert!(app.tab().content.lines[0].contains("No preview provider accepted"));
    assert!(app.tab().content.lines[1].contains("PreviewProvider"));
}

#[cfg(feature = "rich-media")]
#[test]
fn app_uses_metadata_and_explicit_actions_for_png() {
    let fixture = TestRepo::new();
    fixture.write("preview.png", common_preview_png_fixture());
    fixture.commit_all("initial");

    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("common-file"));
    assert!(!app.tab().content.show_line_numbers);
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "Format: PNG")
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "Dimensions: 4 x 2")
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line.contains("Press o"))
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .all(|line| !line.contains('▀'))
    );

    let metadata = app.tab().content.lines.clone();
    app.handle_key(key(KeyCode::Char('i')));
    assert_eq!(app.tab().content.lines, metadata);
}

#[cfg(feature = "rich-media")]
#[test]
fn app_uses_the_builtin_common_file_provider_for_every_pdf_page() {
    let fixture = TestRepo::new();
    fixture.write(
        "preview.pdf",
        common_preview_pdf_fixture(&[Some("first page"), Some("second page")]),
    );
    fixture.commit_all("initial");

    let app = ready_app(fixture.root().to_path_buf()).unwrap();
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("common-file"));
    assert!(!app.tab().content.show_line_numbers);
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "Pages: 2")
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "Page 1 / 2")
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "Page 2 / 2")
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line.contains("second page"))
    );
}

#[cfg(feature = "rich-media")]
#[test]
fn pdf_uses_the_same_o_and_clickable_open_action_without_image_fallback() {
    let fixture = TestRepo::new();
    fixture.write(
        "preview.pdf",
        common_preview_pdf_fixture(&[Some("system open")]),
    );
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let original = app.tab().content.lines.clone();
    let backend = TestBackend::new(100, 22);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(rendered.contains("[Open]"));

    let open = app.ui_regions.external_open_button;
    app.handle_mouse(mouse_down(open.x, open.y));
    settle(&mut app);

    assert_eq!(app.tab().content.lines, original);
    assert!(
        app.external_open_status_message()
            .is_some_and(|message| message.contains("unavailable"))
    );
}

#[test]
fn unknown_file_requires_o_confirmation_while_enter_previews_internally() {
    let fixture = TestRepo::new();
    fixture.write("payload.data", b"\x00\x01\x02\x03");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(key(KeyCode::Char('o')));
    settle(&mut app);
    assert!(
        app.external_open_status_message()
            .is_some_and(|message| message.contains("press o again"))
    );

    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert!(!app.is_external_open_loading());

    app.handle_key(key(KeyCode::Char('o')));
    settle(&mut app);
    assert!(
        app.external_open_status_message()
            .is_some_and(|message| message.contains("press o again"))
    );
    let backend = TestBackend::new(100, 22);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("[Open anyway]"));

    let open = app.ui_regions.external_open_button;
    app.handle_mouse(mouse_down(open.x, open.y));
    settle(&mut app);
    assert!(
        app.external_open_status_message()
            .is_some_and(|message| message.contains("unavailable"))
    );
}

#[test]
fn script_activation_is_blocked_before_the_system_adapter() {
    let fixture = TestRepo::new();
    fixture.write("payload.sh", "#!/bin/sh\necho unsafe\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(key(KeyCode::Char('o')));
    settle(&mut app);

    assert!(
        app.external_open_status_message()
            .is_some_and(|message| message.contains("blocked") && message.contains("script"))
    );
}

#[cfg(feature = "rich-media")]
#[test]
fn app_uses_the_builtin_common_file_provider_for_docx() {
    let fixture = TestRepo::new();
    fixture.write("preview.docx", common_preview_docx_fixture());
    fixture.commit_all("initial");

    let app = ready_app(fixture.root().to_path_buf()).unwrap();
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("common-file"));
    assert!(!app.tab().content.show_line_numbers);
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "Format: DOCX")
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "Title: Integration preview")
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "# Document heading")
    );
}

#[cfg(feature = "rich-media")]
#[test]
fn app_does_not_render_a_script_disguised_as_a_pdf() {
    let fixture = TestRepo::new();
    fixture.write("payload.pdf", "#!/bin/sh\necho should-not-render\n");
    fixture.commit_all("initial");

    let app = ready_app(fixture.root().to_path_buf()).unwrap();
    assert_eq!(app.tab().content.provider.as_deref(), Some("common-file"));
    assert!(!app.tab().content.show_line_numbers);
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line.contains("Format mismatch"))
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .all(|line| !line.contains("should-not-render"))
    );
}

#[test]
fn app_accepts_a_custom_pdf_preview_provider() {
    struct FakePdfProvider;

    impl PreviewProvider for FakePdfProvider {
        fn id(&self) -> &'static str {
            "fake-pdf"
        }

        fn preview(&self, request: &PreviewRequest<'_>) -> anyhow::Result<Option<PreviewContent>> {
            if request
                .absolute_path
                .extension()
                .and_then(|value| value.to_str())
                == Some("pdf")
            {
                return Ok(Some(PreviewContent::new(vec!["PDF page one".to_owned()])));
            }
            Ok(None)
        }
    }

    let fixture = TestRepo::new();
    fixture.write("design.pdf", b"%PDF-1.7\0fixture");
    fixture.commit_all("initial");
    let mut registry = PreviewRegistry::with_builtins();
    registry.register(FakePdfProvider);

    let app = ready_app_with_preview_registry(fixture.root().to_path_buf(), registry).unwrap();
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("fake-pdf"));
    assert_eq!(app.tab().content.lines, ["PDF page one"]);
}

#[cfg(feature = "rich-media")]
fn common_preview_png_fixture() -> Vec<u8> {
    let image = image::DynamicImage::ImageRgba8(image::ImageBuffer::from_fn(4, 2, |x, _| {
        if x < 2 {
            image::Rgba([0, 0, 0, 255])
        } else {
            image::Rgba([255, 255, 255, 255])
        }
    }));
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

#[cfg(feature = "rich-media")]
fn common_preview_pdf_fixture(pages: &[Option<&str>]) -> Vec<u8> {
    use lopdf::{Document, Object, Stream, content::Operation, dictionary};

    let mut document = Document::with_version("1.5");
    let pages_id = document.new_object_id();
    let font_id = document.add_object(lopdf::dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let resources_id = document.add_object(lopdf::dictionary! {
        "Font" => lopdf::dictionary! { "F1" => font_id },
    });
    let mut page_ids = Vec::new();
    for text in pages {
        let operations = text.map_or_else(Vec::new, |text| {
            vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
                Operation::new("Td", vec![48.into(), 700.into()]),
                Operation::new("Tj", vec![Object::string_literal(text)]),
                Operation::new("ET", vec![]),
            ]
        });
        let content = lopdf::content::Content { operations }.encode().unwrap();
        let content_id = document.add_object(Stream::new(lopdf::dictionary! {}, content));
        let page_id = document.add_object(lopdf::dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        page_ids.push(page_id);
    }
    document.objects.insert(
        pages_id,
        Object::Dictionary(lopdf::dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => i64::try_from(page_ids.len()).unwrap(),
        }),
    );
    let catalog_id = document.add_object(lopdf::dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

#[cfg(feature = "rich-media")]
fn common_preview_docx_fixture() -> Vec<u8> {
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file("[Content_Types].xml", options).unwrap();
    writer
        .write_all(br#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#)
        .unwrap();
    writer.start_file("docProps/core.xml", options).unwrap();
    writer
        .write_all(br#"<?xml version="1.0"?><cp:coreProperties xmlns:cp="x" xmlns:dc="d"><dc:title>Integration preview</dc:title></cp:coreProperties>"#)
        .unwrap();
    writer.start_file("word/document.xml", options).unwrap();
    writer
        .write_all(br#"<?xml version="1.0"?><w:document xmlns:w="w"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Document heading</w:t></w:r></w:p></w:body></w:document>"#)
        .unwrap();
    writer.finish().unwrap().into_inner()
}

#[cfg(unix)]
#[test]
fn all_files_expands_a_directory_symlink_and_previews_a_file_inside_it() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().unwrap();
    let workspace = parent.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("linked-framework");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inner.txt"), "inside-linked-directory-3a5e\n").unwrap();
    symlink(&target, workspace.join("a-linked-dir")).unwrap();

    let mut app = ready_app(workspace).unwrap();

    // The directory symlink is an expandable directory row, not a leaf.
    let link_entry = app
        .all_entries
        .iter()
        .find(|entry| entry.relative == Path::new("a-linked-dir"))
        .cloned()
        .expect("the directory symlink is present in the tree");
    assert!(link_entry.is_dir, "a directory symlink must be expandable");

    // The symlink target is lazy-loaded on first expand.
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);

    // Select the file reached through the link and preview its content.
    app.handle_key(key(KeyCode::Down));
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-linked-dir/inner.txt"))
    );
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    let content = app.tab().content.lines.join("\n");
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(content.contains("inside-linked-directory-3a5e"));
}

#[cfg(unix)]
#[test]
fn all_files_follows_an_internal_file_symlink_and_previews_target_content() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("z-target.txt");
    fs::write(&target, "internal-target-content-1d61\n").unwrap();
    symlink("z-target.txt", workspace.path().join("a-link.txt")).unwrap();

    let app = ready_app(workspace.path().to_path_buf()).unwrap();
    let content = app.tab().content.lines.join("\n");

    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-link.txt"))
    );
    // All Files follows the link and previews the target file as if it were a
    // regular file: the target content shows and the text provider handles it.
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(content.contains("internal-target-content-1d61"));
}

#[cfg(unix)]
#[test]
fn all_files_follows_an_external_file_symlink_and_previews_target_content() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("a-secret-notes.txt");
    fs::write(&outside_file, "external-target-content-4c02\n").unwrap();
    symlink(&outside_file, workspace.path().join("a-link.txt")).unwrap();

    let app = ready_app(workspace.path().to_path_buf()).unwrap();
    let content = app.tab().content.lines.join("\n");

    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-link.txt"))
    );
    // A file symlink pointing outside the workspace is followed too: All Files
    // is a filesystem view, so the user sees the linked file's content.
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(content.contains("external-target-content-4c02"));
}

#[cfg(unix)]
#[test]
fn all_files_treats_a_directory_symlink_as_an_expandable_directory() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("AspectCore-Framework");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("README.md"), "directory-target-content-778e").unwrap();
    symlink(&target, workspace.path().join("AspectCore-Framework")).unwrap();

    let mut app = ready_app(workspace.path().to_path_buf()).unwrap();

    // A directory symlink is a directory row: it is expandable and is not
    // rendered through the link-text "symlink" preview provider.
    let link_entry = app
        .visible_entries()
        .iter()
        .find(|entry| entry.relative == Path::new("AspectCore-Framework"))
        .cloned()
        .expect("the directory symlink is present in the tree");
    assert!(
        link_entry.is_dir,
        "a directory symlink must be an expandable directory"
    );
    assert_ne!(app.tab().content.provider.as_deref(), Some("symlink"));

    // Selecting the directory symlink no longer shows an info pane (VS
    // Code-style directories have no preview); the hint is shown instead.
    // The resolved real path remains available via the `Y` copy action.
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("AspectCore-Framework"))
    );
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert_eq!(
        app.tab().content.lines,
        ["Select a file to preview its contents."]
    );
}

#[cfg(unix)]
#[test]
fn all_files_tree_marks_symlinks_with_their_target_and_header_shows_real_path() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("real-target.txt");
    fs::write(&target, "linked-file-body\n").unwrap();
    symlink(&target, workspace.path().join("a-link.txt")).unwrap();

    let mut app = ready_app(workspace.path().to_path_buf()).unwrap();

    // The tree row surfaces the symlink target after a ⇢ marker. Wide layout so
    // the (short, relative) marker text is not truncated away.
    let backend = TestBackend::new(160, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains('⇢'), "tree marks a symlink with ⇢");
    // The entry itself carries the raw link target regardless of pane width.
    let link_entry = app
        .visible_entries()
        .iter()
        .find(|entry| entry.relative == Path::new("a-link.txt"))
        .cloned()
        .expect("the file symlink is present in the tree");
    assert_eq!(link_entry.symlink_target.as_deref(), Some(target.as_path()));

    // Selecting and previewing the link surfaces its canonical real path in the
    // content header (↗ marker), alongside the followed text content.
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-link.txt"))
    );
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    let real_path = app
        .selected_symlink_real_path()
        .expect("a selected symlink resolves to a real path");
    assert_eq!(real_path, target.canonicalize().unwrap());

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(
        rendered.contains('↗'),
        "content header marks the resolved link path with ↗"
    );
}

#[cfg(unix)]
#[test]
fn git_changes_preview_does_not_follow_a_changed_symlink() {
    use std::os::unix::fs::symlink;

    let fixture = TestRepo::new();
    fixture.write("inside.txt", "inside\n");
    symlink("inside.txt", fixture.root().join("link.txt")).unwrap();
    fixture.commit_all("initial symlink");

    let outside = tempfile::tempdir().unwrap();
    let secret = "changed-symlink-external-secret-97b8";
    let outside_file = outside.path().join("secret.txt");
    fs::write(&outside_file, secret).unwrap();
    fs::remove_file(fixture.root().join("link.txt")).unwrap();
    symlink(&outside_file, fixture.root().join("link.txt")).unwrap();

    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    let content = app.tab().content.lines.join("\n");

    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert!(content.contains(&outside_file.display().to_string()));
    assert!(!content.contains(secret));
}

#[cfg(unix)]
#[test]
fn fifo_preview_returns_promptly_with_a_safe_message() {
    completes_within("FIFO preview and App drop", || {
        let workspace = tempfile::tempdir().unwrap();
        make_fifo(&workspace.path().join("pipe"));

        let app = ready_app(workspace.path().to_path_buf()).unwrap();
        let content = app.tab().content.lines.join("\n");
        assert!(content.contains("FIFO (named pipe)"));
        assert!(content.contains("reads only regular files"));
        drop(app);
    });
}

#[cfg(unix)]
#[test]
fn untracked_symlink_to_fifo_diff_and_worker_drop_return_promptly() {
    use std::os::unix::fs::symlink;

    completes_within("untracked symlink diff and WorkerRuntime drop", || {
        let fixture = TestRepo::new();
        let outside = tempfile::tempdir().unwrap();
        let fifo = outside.path().join("pipe");
        make_fifo(&fifo);
        symlink(&fifo, fixture.root().join("pipe-link")).unwrap();

        let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
        app.set_tree_scope(TreeScope::GitChanges);
        app.wait_for_background();
        let diff = app.tab().content.lines.join("\n");
        assert!(diff.contains("── UNTRACKED ──"));
        assert!(diff.contains("new file mode 120000"));
        assert!(diff.contains(&format!("+{}", fifo.display())));
        drop(app);
    });
}

#[test]
fn visual_focus_cues_identify_tabs_tree_and_content_without_backgrounds() {
    let fixture = TestRepo::new();
    fixture.write("file.txt", "hello\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let tree_heading = terminal
        .backend()
        .buffer()
        .cell((app.ui_regions.tree_body.x, app.ui_regions.tree_body.y))
        .unwrap();
    assert_eq!(tree_heading.symbol(), "●");
    assert_eq!(tree_heading.fg, Color::Rgb(127, 183, 215));
    assert!(!tree_heading.modifier.contains(Modifier::REVERSED));
    assert!(!tree_heading.modifier.contains(Modifier::UNDERLINED));
    assert_eq!(tree_heading.bg, Color::Reset);
    let selected_row = terminal
        .backend()
        .buffer()
        .cell((app.ui_regions.tree_inner.x, app.ui_regions.tree_inner.y))
        .unwrap();
    assert_eq!(selected_row.symbol(), "▌");
    assert_eq!(selected_row.bg, Color::Reset);
    assert!(!selected_row.modifier.contains(Modifier::REVERSED));
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("● Files"));
    assert!(rendered.contains("Tree"));
    assert!(!rendered.contains("┌"));
    assert!(!rendered.contains("┐"));

    app.handle_key(key(KeyCode::Char('l')));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let content_heading = terminal
        .backend()
        .buffer()
        .cell((
            app.ui_regions.content_body.x + 1,
            app.ui_regions.content_body.y,
        ))
        .unwrap();
    assert_eq!(content_heading.symbol(), "●");
    assert_eq!(content_heading.fg, Color::Rgb(182, 166, 232));
    assert!(!content_heading.modifier.contains(Modifier::REVERSED));
    assert!(!content_heading.modifier.contains(Modifier::UNDERLINED));
    let unfocused_tree_heading = terminal
        .backend()
        .buffer()
        .cell((app.ui_regions.tree_body.x, app.ui_regions.tree_body.y))
        .unwrap();
    assert_ne!(unfocused_tree_heading.symbol(), "●");
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("● Preview"));
    assert!(rendered.contains("Content"));

    app.tab_mut().content.scroll = 99;
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("hello"));

    app.handle_key(key(KeyCode::Char('h')));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("Tree"));
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset)
    );

    let backend = TestBackend::new(200, 20);
    let mut wide_terminal = Terminal::new(backend).unwrap();
    wide_terminal
        .draw(|frame| ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(app.ui_regions.tree_body.width, 36);
    assert_eq!(app.ui_regions.content_body.x, 37);
}

#[test]
fn all_files_aligns_directory_and_file_labels_with_a_blank_file_disclosure_slot() {
    let fixture = TestRepo::new();
    fixture.write("folder/nested.txt", "nested\n");
    fixture.write("plain.txt", "plain\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    // Expand "folder" so its child is visible for the alignment check.
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    let backend = TestBackend::new(80, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let directory_row = app
        .visible_entries()
        .iter()
        .position(|entry| entry.relative == Path::new("folder"))
        .unwrap();
    let file_row = app
        .visible_entries()
        .iter()
        .position(|entry| entry.relative == Path::new("plain.txt"))
        .unwrap();
    let directory_y = app.ui_regions.tree_inner.y + u16::try_from(directory_row).unwrap();
    let file_y = app.ui_regions.tree_inner.y + u16::try_from(file_row).unwrap();
    let label_start = |row, first_character| {
        (app.ui_regions.tree_inner.x..app.ui_regions.tree_inner.right())
            .find(|&column| {
                terminal
                    .backend()
                    .buffer()
                    .cell((column, row))
                    .is_some_and(|cell| cell.symbol() == first_character)
            })
            .unwrap()
    };
    let directory_label_x = label_start(directory_y, "f");
    let file_label_x = label_start(file_y, "p");

    assert_eq!(directory_label_x, file_label_x);
    assert_eq!(
        terminal
            .backend()
            .buffer()
            .cell((directory_label_x - 2, directory_y))
            .unwrap()
            .symbol(),
        "▾"
    );
    for column in (file_label_x - 2)..file_label_x {
        assert_eq!(
            terminal
                .backend()
                .buffer()
                .cell((column, file_y))
                .unwrap()
                .symbol(),
            " "
        );
    }
}

#[test]
fn all_files_uses_a_small_aligned_change_gutter() {
    let fixture = TestRepo::new();
    fixture.write("changed-dir/nested.txt", "before nested\n");
    fixture.write("root.txt", "before root\n");
    fixture.commit_all("initial");
    fixture.write("changed-dir/nested.txt", "after nested\n");
    fixture.write("root.txt", "after root\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(80, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let hint_x = app
        .ui_regions
        .tree_inner
        .x
        .saturating_add(app.ui_regions.tree_inner.width)
        .saturating_sub(2);
    let directory_hint = terminal
        .backend()
        .buffer()
        .cell((hint_x, app.ui_regions.tree_inner.y))
        .unwrap();
    assert_eq!(directory_hint.symbol(), "•");
    assert_eq!(UnicodeWidthStr::width(directory_hint.symbol()), 1);
    assert_eq!(directory_hint.fg, Color::Rgb(208, 154, 105));
    assert!(!directory_hint.modifier.contains(Modifier::BOLD));
    assert_eq!(directory_hint.bg, Color::Reset);

    let file_hint = terminal
        .backend()
        .buffer()
        .cell((hint_x, app.ui_regions.tree_inner.y + 1))
        .unwrap();
    assert_eq!(file_hint.symbol(), "ᴍ");
    assert_eq!(UnicodeWidthStr::width(file_hint.symbol()), 1);
    assert_eq!(file_hint.fg, Color::Rgb(208, 154, 105));
    assert!(!file_hint.modifier.contains(Modifier::BOLD));
    assert_eq!(file_hint.bg, Color::Reset);

    let trailing_spacer = terminal
        .backend()
        .buffer()
        .cell((hint_x + 1, app.ui_regions.tree_inner.y))
        .unwrap();
    assert_eq!(trailing_spacer.symbol(), " ");
    assert_eq!(hint_x, app.ui_regions.tree_inner.right() - 2);

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let changed_row = app
        .visible_git_rows()
        .iter()
        .position(|row| row.status.is_some())
        .unwrap();
    let git_hint = terminal
        .backend()
        .buffer()
        .cell((
            app.ui_regions.tree_inner.right() - 2,
            app.ui_regions.tree_inner.y + u16::try_from(changed_row).unwrap(),
        ))
        .unwrap();
    assert_eq!(git_hint.symbol(), "ᴍ");
    assert_eq!(UnicodeWidthStr::width(git_hint.symbol()), 1);
    assert!(!git_hint.modifier.contains(Modifier::BOLD));
}

#[test]
fn git_repository_change_count_stays_fixed_right_when_details_are_truncated() {
    let fixture = TestRepo::new();
    for index in 0..12 {
        fixture.write(&format!("tracked-{index:02}.txt"), "before\n");
    }
    fixture.commit_all("initial");
    fixture.git(&[
        "checkout",
        "--quiet",
        "-b",
        "feature/a-very-long-branch-name-for-sidebar-layout",
    ]);
    for index in 0..12 {
        fixture.write(&format!("tracked-{index:02}.txt"), "after\n");
    }

    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    let repository_row = app
        .visible_git_rows()
        .iter()
        .position(|row| {
            matches!(
                row.kind,
                GitRowKind::Repository {
                    change_count: 12,
                    ..
                }
            )
        })
        .expect("dirty repository row");
    assert!(
        !app.visible_git_rows()[repository_row]
            .detail
            .contains("12 files")
    );

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let row_y = app.ui_regions.tree_inner.y + u16::try_from(repository_row).unwrap();
    let count_x = app.ui_regions.tree_inner.right() - 3;
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer.cell((count_x - 1, row_y)).unwrap().symbol(), " ");
    assert_eq!(buffer.cell((count_x, row_y)).unwrap().symbol(), "1");
    assert_eq!(buffer.cell((count_x + 1, row_y)).unwrap().symbol(), "2");
    assert_eq!(buffer.cell((count_x + 2, row_y)).unwrap().symbol(), " ");
    for column in count_x..=count_x + 1 {
        assert_eq!(
            buffer.cell((column, row_y)).unwrap().fg,
            Color::Rgb(208, 154, 105)
        );
    }
    let rendered_row = (app.ui_regions.tree_inner.x..app.ui_regions.tree_inner.right())
        .map(|column| buffer.cell((column, row_y)).unwrap().symbol())
        .collect::<String>();
    assert!(rendered_row.contains('…'));
    assert!(!rendered_row.contains("feature/a-very-long-branch-name-for-sidebar-layout"));
}

#[test]
fn divider_drag_resizes_tree_with_minimum_tree_and_content_widths() {
    let fixture = TestRepo::new();
    fixture.write("file.txt", "hello\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.ui_regions.tree_body.width, 36);
    let drag_row = app.ui_regions.divider.y + 2;
    app.handle_mouse(mouse_down(app.ui_regions.divider.x, drag_row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 50, drag_row));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.ui_regions.tree_body.width, 50);
    assert_eq!(app.ui_regions.divider.x, 50);
    assert_eq!(app.ui_regions.content_body.x, 51);
    assert_eq!(
        terminal
            .backend()
            .buffer()
            .cell((app.ui_regions.divider.x, drag_row))
            .unwrap()
            .symbol(),
        "┃"
    );
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 50, drag_row));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(
        terminal
            .backend()
            .buffer()
            .cell((app.ui_regions.divider.x, drag_row))
            .unwrap()
            .symbol(),
        "│"
    );

    app.handle_mouse(mouse_down(app.ui_regions.divider.x, drag_row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 0, drag_row));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.ui_regions.tree_body.width, 16);
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0, drag_row));

    app.handle_mouse(mouse_down(app.ui_regions.divider.x, drag_row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 99, drag_row));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.ui_regions.tree_body.width, 75);
    assert_eq!(app.ui_regions.content_body.width, 24);
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 99, drag_row));

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.ui_regions.tree_body.width, 75);
    assert_eq!(app.ui_regions.content_body.width, 24);
}

#[test]
fn divider_drag_with_view_root_set_does_not_panic() {
    let fixture = TestRepo::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.write("src/lib.rs", "pub fn lib() {}\n");
    fixture.write("top.txt", "top\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    app.set_tab_root_for_test(PathBuf::from("src"));

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    // Drag the divider across the full width while the view root is set.
    let drag_row = app.ui_regions.divider.y + 2;
    for column in [80u16, 60, 40, 20, 10, 50, 90] {
        app.handle_mouse(mouse_down(app.ui_regions.divider.x, drag_row));
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            column,
            drag_row,
        ));
        terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
        app.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            column,
            drag_row,
        ));
        terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    }
    assert_eq!(app.tab().files().view_root, Some(PathBuf::from("src")));
}

#[test]
fn divider_drag_resizes_right_docked_tree() {
    let fixture = TestRepo::new();
    fixture.write("file.txt", "hello\n");
    fixture.commit_all("initial");
    let mut app = App::with_system_open_disabled(fixture.root().to_path_buf()).unwrap();
    app.set_tree_side(TreeSide::Right);
    app.set_tree_hidden(false);
    settle(&mut app);
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    // Right-docked: content first, then divider, then tree at the right edge.
    assert_eq!(app.ui_regions.tree_body.width, 36);
    assert!(app.ui_regions.tree_body.x > app.ui_regions.content_body.x);
    assert_eq!(app.ui_regions.tree_body.right(), 100);
    let drag_row = app.ui_regions.divider.y + 2;

    // Dragging the divider left widens the right-docked tree.
    app.handle_mouse(mouse_down(app.ui_regions.divider.x, drag_row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 50, drag_row));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.ui_regions.tree_body.width, 49);
    assert_eq!(app.ui_regions.divider.x, 50);
    assert_eq!(app.ui_regions.content_body.x, 0);
    assert_eq!(app.ui_regions.content_body.width, 50);
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 50, drag_row));

    // Dragging far right clamps to the minimum tree width.
    app.handle_mouse(mouse_down(app.ui_regions.divider.x, drag_row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 99, drag_row));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.ui_regions.tree_body.width, 16);
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 99, drag_row));

    // Dragging far left clamps to the maximum tree width (content minimum).
    app.handle_mouse(mouse_down(app.ui_regions.divider.x, drag_row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 0, drag_row));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.ui_regions.tree_body.width, 75);
    assert_eq!(app.ui_regions.content_body.width, 24);
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0, drag_row));
}

#[test]
fn ui_split_layout_uses_terminal_default_background_in_both_scopes() {
    let fixture = TestRepo::new();
    fixture.write("a-clean.txt", "hello\n");
    fixture.write("b-changed.txt", "before\n");
    fixture.commit_all("initial");
    fixture.write("b-changed.txt", "after\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(80, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert_eq!(app.ui_regions.tree_body.x, 0);
    assert_eq!(app.ui_regions.content_body.x, 29);
    assert_eq!(app.ui_regions.content_body.width, 51);
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset),
        "the UI must inherit the terminal background"
    );

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let focused_tab = terminal
        .backend()
        .buffer()
        .cell((app.ui_regions.tab_bar.x + 2, app.ui_regions.tab_bar.y))
        .unwrap();
    assert!(focused_tab.modifier.contains(Modifier::BOLD));
    assert_eq!(focused_tab.bg, Color::Reset);

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("Diff"));
    assert!(rendered.contains("+after"));
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset)
    );
}

#[test]
fn mouse_switches_scope_selects_rows_and_scrolls_the_pointed_pane() {
    let fixture = TestRepo::new();
    fixture.write("a-clean.txt", "clean\n");
    fixture.write("b-changed.txt", "before b\n");
    fixture.write("c-changed.txt", "before c\n");
    fixture.commit_all("initial");
    fixture.write("b-changed.txt", "after b\n");
    fixture.write("c-changed.txt", "after c\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(app.focused_pane, FocusPane::Tree);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("b-changed.txt"))
    );
    assert_eq!(app.tab().content.mode, ContentMode::Diff);

    app.handle_mouse(mouse_down(
        app.ui_regions.tree_inner.x,
        // Row zero is the selectable repository header.
        app.ui_regions.tree_inner.y + 2,
    ));
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("c-changed.txt"))
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+after c")
    );

    app.handle_mouse(mouse(
        MouseEventKind::ScrollDown,
        app.ui_regions.content_inner.x,
        app.ui_regions.content_inner.y,
    ));
    assert_eq!(app.focused_pane, FocusPane::Content);
    assert_eq!(app.tab().content.scroll, 3);

    app.set_tree_scope(TreeScope::AllFiles);
    settle(&mut app);
    assert_eq!(app.tree_scope, TreeScope::AllFiles);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    app.handle_mouse(mouse(
        MouseEventKind::ScrollDown,
        app.ui_regions.tree_inner.x,
        app.ui_regions.tree_inner.y,
    ));
    assert_eq!(app.focused_pane, FocusPane::Tree);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("c-changed.txt"))
    );
}

#[test]
fn preview_mouse_drag_selects_visible_text_and_ctrl_c_queues_exact_copy() {
    let fixture = TestRepo::new();
    fixture.write("notes.txt", "alpha beta\nsecond line\nthird\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert!(format!("{:?}", terminal.backend().buffer()).contains("^C"));
    let text_x = app.ui_regions.content_inner.x + 4;
    let first_row = app.ui_regions.content_inner.y;
    app.handle_mouse(mouse_down(text_x + 6, first_row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        text_x + 10,
        first_row + 1,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        text_x + 10,
        first_row + 1,
    ));

    assert_eq!(app.focused_pane, FocusPane::Content);
    assert_eq!(
        app.selected_preview_text().as_deref(),
        Some("beta\nsecond line")
    );
    assert_eq!(
        app.clipboard_status.as_deref(),
        Some("Copying 16 characters…")
    );
    app.handle_key(modified_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(!app.should_quit());
    assert_eq!(
        app.clipboard_status.as_deref(),
        Some("Copying 16 characters…")
    );
    app.handle_key(modified_key(
        KeyCode::Char('C'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert_eq!(
        app.clipboard_status.as_deref(),
        Some("Copying 16 characters…")
    );
    app.handle_key(modified_key(KeyCode::Char('c'), KeyModifiers::SUPER));
    assert_eq!(
        app.clipboard_status.as_deref(),
        Some("Copying 16 characters…")
    );

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let first_selected_cell = terminal
        .backend()
        .buffer()
        .cell((text_x + 6, first_row))
        .unwrap();
    assert_eq!(first_selected_cell.symbol(), "b");
    assert!(first_selected_cell.modifier.contains(Modifier::REVERSED));
    let line_number = terminal
        .backend()
        .buffer()
        .cell((app.ui_regions.content_inner.x, first_row))
        .unwrap();
    assert!(!line_number.modifier.contains(Modifier::REVERSED));
    assert!(format!("{:?}", terminal.backend().buffer()).contains("Copying 16 characters"));

    app.handle_mouse(mouse_down(
        app.ui_regions.tree_inner.x,
        app.ui_regions.tree_inner.y,
    ));
    assert!(app.selected_preview_text().is_none());
}

#[test]
fn default_diff_content_can_be_mouse_selected_and_copied() {
    let fixture = TestRepo::new();
    fixture.write("changed.txt", "before\n");
    fixture.commit_all("initial");
    fixture.write("changed.txt", "after\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    assert_eq!(app.tab().content.mode, ContentMode::Diff);
    assert!(app.tab().content.show_line_numbers);
    let column = app.ui_regions.content_inner.x;
    let row_text = |row: u16| -> String {
        (column..app.ui_regions.content_inner.right())
            .filter_map(|x| terminal.backend().buffer().cell((x, row)))
            .map(|cell| cell.symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    };
    let deleted_row = (app.ui_regions.content_inner.y..app.ui_regions.content_inner.bottom())
        .find(|&row| row_text(row).ends_with("-before"))
        .unwrap();
    let added_row = (app.ui_regions.content_inner.y..app.ui_regions.content_inner.bottom())
        .find(|&row| row_text(row).ends_with("+after"))
        .unwrap();
    let deleted_number = terminal
        .backend()
        .buffer()
        .cell((column, deleted_row))
        .unwrap();
    assert_eq!(deleted_number.symbol(), "1");
    assert_eq!(deleted_number.fg, Color::Rgb(215, 109, 119));
    assert!(deleted_number.modifier.contains(Modifier::BOLD));
    let added_number = terminal
        .backend()
        .buffer()
        .cell((column + 2, added_row))
        .unwrap();
    assert_eq!(added_number.symbol(), "1");
    assert_eq!(added_number.fg, Color::Rgb(134, 184, 111));
    assert!(added_number.modifier.contains(Modifier::BOLD));
    let added_marker = terminal
        .backend()
        .buffer()
        .cell((column + 6, added_row))
        .unwrap();
    assert_eq!(added_marker.symbol(), "+");
    assert_eq!(added_marker.fg, Color::Rgb(134, 184, 111));
    assert!(added_marker.modifier.contains(Modifier::BOLD));

    app.handle_mouse(mouse_down(column + 7, added_row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        column + 11,
        added_row,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        column + 11,
        added_row,
    ));

    assert_eq!(app.selected_content_text().as_deref(), Some("after"));
    app.handle_key(modified_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(
        app.clipboard_status.as_deref(),
        Some("Copying 5 characters…")
    );

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let selected = terminal
        .backend()
        .buffer()
        .cell((column + 7, added_row))
        .unwrap();
    assert_eq!(selected.symbol(), "a");
    assert!(selected.modifier.contains(Modifier::REVERSED));
}

#[test]
fn y_key_copies_relative_path_of_selected_entry() {
    let fixture = TestRepo::new();
    fixture.write("notes.txt", "hello\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(key(KeyCode::Char('y')));

    let status = app
        .clipboard_status
        .as_deref()
        .expect("clipboard_status should be set after pressing y");
    assert!(
        status.contains("Copied path"),
        "unexpected status: {status}"
    );
    assert!(status.contains("notes.txt"), "unexpected status: {status}");
}

#[test]
fn uppercase_y_key_copies_absolute_path_of_selected_entry() {
    let fixture = TestRepo::new();
    fixture.write("notes.txt", "hello\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(key(KeyCode::Char('Y')));

    let status = app
        .clipboard_status
        .as_deref()
        .expect("clipboard_status should be set after pressing Y");
    assert!(
        status.contains("Copied absolute path"),
        "unexpected status: {status}"
    );
    assert!(status.contains("notes.txt"), "unexpected status: {status}");
}

#[test]
fn y_key_copies_directory_path_with_trailing_slash() {
    let fixture = TestRepo::new();
    let src = fixture.root().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("lib.rs"), "// lib\n").unwrap();
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Select the "src" directory entry.
    let idx = app
        .all_entries
        .iter()
        .position(|entry| entry.relative == Path::new("src"))
        .expect("src directory exists in the tree");
    app.tab_mut().tree_state.select(Some(idx));

    app.handle_key(key(KeyCode::Char('y')));

    let status = app
        .clipboard_status
        .as_deref()
        .expect("clipboard_status should be set after pressing y");
    assert!(
        status.ends_with("src/"),
        "directory path should end with a trailing slash: {status}"
    );
}

#[test]
fn info_mouse_selection_maps_the_visual_inset_to_the_exact_content_row() {
    let fixture = TestRepo::new();
    fixture.write("src/lib.rs", "pub fn first() {}\npub fn second() {}\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    // Open the file so the content pane has selectable text (directories no
    // longer show an info preview). src defaults to collapsed, so expand it
    // first, then navigate to src/lib.rs.
    app.handle_key(key(KeyCode::Enter)); // expand src
    settle(&mut app);
    app.handle_key(key(KeyCode::Down)); // src → src/lib.rs
    app.handle_key(key(KeyCode::Enter)); // preview lib.rs
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let column = app.ui_regions.content_inner.x;
    // Content is rendered one row below content_inner, so line index 0 is
    // visible at y + 1 rather than y. Drag across the first line past the
    // line-number gutter.
    let row = app.ui_regions.content_inner.y + 1;
    let drag_column = column + 12;
    app.handle_mouse(mouse_down(column, row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        drag_column,
        row,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        drag_column,
        row,
    ));

    let selected_text = app.selected_content_text();
    assert!(
        selected_text
            .as_deref()
            .is_some_and(|text| text.contains("pub")),
        "expected selection to include the file's first line, got {selected_text:?}"
    );
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    // The selected row carries the reversed modifier; the row above does not.
    let selected = terminal
        .backend()
        .buffer()
        .cell((drag_column, row))
        .unwrap();
    assert!(selected.modifier.contains(Modifier::REVERSED));
    let row_above = terminal
        .backend()
        .buffer()
        .cell((drag_column, row - 1))
        .unwrap();
    assert!(!row_above.modifier.contains(Modifier::REVERSED));
}

#[test]
fn clickable_refresh_control_updates_the_current_git_changes_tree() {
    let fixture = TestRepo::new();
    fixture.write("clean.txt", "clean\n");
    fixture.commit_all("initial");
    fixture.write("first-change.txt", "first\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    fixture.write("second-change.txt", "second\n");

    app.handle_mouse(mouse_down(
        app.ui_regions.refresh_button.x,
        app.ui_regions.refresh_button.y,
    ));
    settle(&mut app);

    assert_eq!(app.tree_scope, TreeScope::GitChanges);
    assert_eq!(app.changed_count, 2);
    let changed_paths: Vec<_> = app
        .visible_entries()
        .iter()
        .map(|entry| entry.relative.clone())
        .collect();
    assert_eq!(
        changed_paths,
        [
            PathBuf::from("first-change.txt"),
            PathBuf::from("second-change.txt")
        ]
    );
    assert!(
        app.last_error.is_none(),
        "refresh left an application error: {:?}",
        app.last_error
    );
}

#[test]
fn diff_mode_cycles_between_changed_files() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "before a\n");
    fixture.write("b.txt", "clean\n");
    fixture.write("c.txt", "before c\n");
    fixture.commit_all("initial");
    fixture.write("a.txt", "after a\n");
    fixture.write("c.txt", "after c\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("a.txt")));
    app.handle_key(key(KeyCode::Char('n')));
    settle(&mut app);
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("c.txt")));
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line == "+after c")
    );
    app.handle_key(key(KeyCode::Char('N')));
    settle(&mut app);
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("a.txt")));
}

#[test]
fn diff_rows_show_line_stats_and_reviewed_versions_become_stale_after_refresh() {
    let fixture = TestRepo::new();
    fixture.write("review.txt", "old one\nold two\n");
    fixture.commit_all("initial");
    fixture.write("review.txt", "new one\nold two\nadded\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    let render = |app: &mut App| {
        let backend = TestBackend::new(120, 22);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    };

    let initial = render(&mut app);
    assert!(initial.contains('○'));
    assert!(initial.contains("+2"));
    assert!(initial.contains("-1"));
    assert!(initial.contains("0/1 reviewed"));

    app.handle_key(key(KeyCode::Char(' ')));
    let reviewed = render(&mut app);
    assert!(reviewed.contains('✓'));
    assert!(reviewed.contains("1/1 reviewed"));

    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    assert!(render(&mut app).contains('✓'));

    fixture.write(
        "review.txt",
        "newer first line\nold two\nadded\nsecond addition\n",
    );
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    let changed = render(&mut app);
    assert!(changed.contains('↻'));
    assert!(changed.contains("+3"));
    assert!(changed.contains("-1"));
    assert!(changed.contains("0/1 reviewed"));
    assert!(changed.contains("1 changed"));

    app.handle_key(key(KeyCode::Char(' ')));
    assert!(render(&mut app).contains('✓'));
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(render(&mut app).contains('○'));
}

#[test]
fn staged_content_change_invalidates_review_even_when_line_counts_match() {
    let fixture = TestRepo::new();
    fixture.write("staged.txt", "before\n");
    fixture.commit_all("initial");
    fixture.write("staged.txt", "after one\n");
    fixture.git(&["add", "staged.txt"]);
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    app.handle_key(key(KeyCode::Char(' ')));

    fixture.write("staged.txt", "after two\n");
    fixture.git(&["add", "staged.txt"]);
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);

    let backend = TestBackend::new(120, 22);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(rendered.contains('↻'));
    assert!(rendered.contains("+1"));
    assert!(rendered.contains("-1"));
}

#[test]
fn file_search_filters_previews_and_reveals_collapsed_paths() {
    let fixture = TestRepo::new();
    fixture.write("docs/readme.md", "documentation\n");
    fixture.write("src/app_controller.rs", "pub fn controller() {}\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(key(KeyCode::Char('/')));
    assert_eq!(app.search_mode(), Some(SearchMode::Files));
    for character in "appc".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    settle(&mut app);

    assert_eq!(app.search_results().len(), 1);
    assert_eq!(
        app.selected_search_result()
            .map(|result| result.path.as_path()),
        Some(Path::new("src/app_controller.rs"))
    );
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line.contains("controller"))
    );

    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(!app.search_is_active());
    assert_eq!(app.tree_scope, TreeScope::AllFiles);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/app_controller.rs"))
    );
    assert!(visible_paths(&app).contains(&PathBuf::from("src/app_controller.rs")));
}

#[test]
fn search_popup_preserves_each_mode_until_the_user_clears_it() {
    let fixture = TestRepo::new();
    fixture.write("src/app.rs", "pub fn needle_app() {}\n");
    fixture.write("src/app_controller.rs", "pub fn needle_controller() {}\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(key(KeyCode::Char('/')));
    for character in "app".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    app.handle_key(key(KeyCode::Down));
    let selected_file = app
        .selected_search_result()
        .map(|result| result.path.clone())
        .unwrap();
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(!app.search_is_active());

    app.handle_key(key(KeyCode::Char('/')));
    assert_eq!(app.search_mode(), Some(SearchMode::Files));
    assert_eq!(app.search_query(), Some("app"));
    assert_eq!(
        app.selected_search_result()
            .map(|result| result.path.as_path()),
        Some(selected_file.as_path())
    );

    app.handle_key(modified_key(
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert_eq!(app.search_mode(), Some(SearchMode::Text));
    assert_eq!(app.search_query(), Some(""));
    for character in "needle".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    settle(&mut app);
    assert_eq!(app.search_results().len(), 2);
    app.handle_key(key(KeyCode::Esc));

    app.handle_key(key(KeyCode::Char('/')));
    assert_eq!(app.search_query(), Some("app"));
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(modified_key(
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert_eq!(app.search_query(), Some("needle"));
    assert_eq!(app.search_results().len(), 2);

    app.handle_key(modified_key(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(app.search_query(), Some(""));
    assert!(app.search_results().is_empty());
}

#[test]
fn search_popup_is_wider_than_the_tree_and_keeps_the_terminal_background() {
    let fixture = TestRepo::new();
    fixture.write("src/lib.rs", "pub fn searchable_library() {}\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();

    app.handle_key(key(KeyCode::Char('/')));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("Open File"));
    assert!(app.ui_regions.search_popup.width > app.ui_regions.tree_body.width);
    assert!(app.ui_regions.search_results.width > app.ui_regions.tree_inner.width);
    assert!(
        terminal
            .backend()
            .buffer()
            .cell((0, 0))
            .is_some_and(|cell| cell.modifier.contains(Modifier::DIM))
    );
    assert!(
        terminal
            .backend()
            .buffer()
            .cell((app.ui_regions.search_popup.x, app.ui_regions.search_popup.y))
            .is_some_and(|cell| !cell.modifier.contains(Modifier::DIM))
    );
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset)
    );
}

#[test]
fn ctrl_t_opens_workspace_search_when_the_terminal_cannot_report_ctrl_shift_f() {
    let fixture = TestRepo::new();
    fixture.write("src/lib.rs", "searchable\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(modified_key(KeyCode::Char('t'), KeyModifiers::CONTROL));

    assert_eq!(app.search_mode(), Some(SearchMode::Text));
}

#[test]
fn a_refresh_reuses_the_saved_text_query_but_updates_its_results() {
    let fixture = TestRepo::new();
    fixture.write("first.txt", "needle one\n");
    fixture.write("second.txt", "nothing yet\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(modified_key(
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    for character in "needle".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    settle(&mut app);
    assert_eq!(app.search_results().len(), 1);
    let selected_before_refresh = app
        .selected_search_result()
        .map(|result| result.path.clone())
        .unwrap();
    app.handle_key(key(KeyCode::Esc));

    fixture.write("second.txt", "needle two\n");
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);
    app.handle_key(modified_key(
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    settle(&mut app);

    assert_eq!(app.search_query(), Some("needle"));
    assert_eq!(app.search_results().len(), 2);
    assert_eq!(
        app.selected_search_result()
            .map(|result| result.path.as_path()),
        Some(selected_before_refresh.as_path())
    );
}

#[test]
fn opening_a_search_result_keeps_changed_files_in_git_and_reveals_clean_files_in_files() {
    let fixture = TestRepo::new();
    fixture.write("changed.txt", "before changed-marker\n");
    fixture.write("clean.txt", "clean-marker\n");
    fixture.commit_all("initial");
    fixture.write("changed.txt", "after changed-marker\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    app.handle_key(modified_key(
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    for character in "changed-marker".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    settle(&mut app);
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(app.tree_scope, TreeScope::GitChanges);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("changed.txt"))
    );

    app.handle_key(modified_key(
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    app.handle_key(modified_key(KeyCode::Char('u'), KeyModifiers::CONTROL));
    for character in "clean-marker".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    settle(&mut app);
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(app.tree_scope, TreeScope::AllFiles);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("clean.txt"))
    );
}

#[test]
fn text_search_streams_safe_matches_toggles_ignored_and_restores_on_escape() {
    let fixture = TestRepo::new();
    fixture.write(".gitignore", "ignored/\n");
    fixture.write("src/visible.rs", "first\nNeedle visible\nlast\n");
    fixture.write("ignored/hidden.rs", "Needle hidden\n");
    fixture.write("binary.bin", b"Needle\0binary");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let original_lines = app.tab().content.lines.clone();

    app.handle_key(modified_key(
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    for character in "needle".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    settle(&mut app);
    assert_eq!(app.search_mode(), Some(SearchMode::Text));
    assert_eq!(app.search_results().len(), 1);
    assert_eq!(app.search_results()[0].path, Path::new("src/visible.rs"));
    assert_eq!(app.search_results()[0].line_number, Some(2));
    assert!(
        app.tab()
            .content
            .highlights
            .get(1)
            .is_some_and(|spans| spans.iter().any(|span| span.kind == HighlightKind::Search))
    );

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert!(format!("{:?}", terminal.backend().buffer()).contains("last Refresh"));

    app.handle_key(key(KeyCode::F(5)));
    settle(&mut app);
    assert_eq!(app.search_results().len(), 2);
    assert!(
        app.search_results()
            .iter()
            .any(|result| result.path == Path::new("ignored/hidden.rs"))
    );
    assert!(
        app.search_results()
            .iter()
            .all(|result| result.path != Path::new("binary.bin"))
    );

    app.handle_key(key(KeyCode::Esc));
    assert!(!app.search_is_active());
    assert_eq!(app.tab().content.lines, original_lines);
}

#[test]
fn preview_find_highlights_navigates_and_hands_off_to_workspace_search() {
    let fixture = TestRepo::new();
    fixture.write(
        "example.ts",
        "const Needle = 1;\nconst other = 2;\nconst needle = 3;\nNeedle();\n",
    );
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    settle(&mut app);

    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    app.handle_key(modified_key(KeyCode::Char('f'), KeyModifiers::CONTROL));
    assert!(app.preview_find_is_active());
    assert!(!app.search_is_active());
    for character in "needle".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }

    assert_eq!(app.preview_find_query(), Some("needle"));
    assert_eq!(app.preview_find_position(), Some((1, 3)));
    assert!(
        app.preview_find_highlights(0)
            .iter()
            .any(|span| span.kind == HighlightKind::Search)
    );
    assert!(
        app.preview_find_highlights(2)
            .iter()
            .any(|span| span.kind == HighlightKind::SearchMatch)
    );

    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.preview_find_position(), Some((2, 3)));
    assert!(
        app.preview_find_highlights(2)
            .iter()
            .any(|span| span.kind == HighlightKind::Search)
    );

    app.handle_key(key(KeyCode::F(2)));
    assert_eq!(app.preview_find_position(), Some((1, 1)));
    assert!(
        app.preview_find_highlights(2)
            .iter()
            .any(|span| span.kind == HighlightKind::Search)
    );

    app.handle_key(modified_key(
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert!(!app.preview_find_is_active());
    assert_eq!(app.search_mode(), Some(SearchMode::Text));
}

#[test]
fn ctrl_f_finds_in_the_current_diff_instead_of_opening_workspace_search() {
    let fixture = TestRepo::new();
    fixture.write("changed.txt", "before needle\n");
    fixture.commit_all("initial");
    fixture.write("changed.txt", "after needle\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(key(KeyCode::Char('d')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
    app.handle_key(modified_key(KeyCode::Char('f'), KeyModifiers::CONTROL));
    for character in "needle".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }

    assert!(app.preview_find_is_active());
    assert!(!app.search_is_active());
    assert!(
        app.preview_find_position()
            .is_some_and(|(_, count)| count > 0)
    );
}

#[test]
fn preview_find_mouse_controls_move_and_close_without_backgrounds() {
    let fixture = TestRepo::new();
    fixture.write("file.txt", "match one\nmatch two\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    settle(&mut app);
    app.open_preview_find();
    for character in "match".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("Find"));
    assert!(rendered.contains("1/2"));
    let next = app.ui_regions.preview_find_next;
    app.handle_mouse(mouse_down(next.x, next.y));
    assert_eq!(app.preview_find_position(), Some((2, 2)));

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let close = app.ui_regions.preview_find_close;
    app.handle_mouse(mouse_down(close.x, close.y));
    assert!(!app.preview_find_is_active());
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset)
    );
}

#[test]
fn preview_find_can_open_while_the_selected_file_is_loading() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "first file\n");
    fixture.write("b.txt", "loading-safe needle\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    app.handle_key(key(KeyCode::End));
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert!(app.is_content_loading());
    app.handle_key(modified_key(KeyCode::Char('f'), KeyModifiers::CONTROL));
    for character in "needle".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    settle(&mut app);

    assert!(app.preview_find_is_active());
    assert!(!app.search_is_active());
    assert_eq!(app.preview_find_position(), Some((1, 1)));
}

#[test]
fn search_mouse_buttons_open_switch_and_close_without_backgrounds() {
    let fixture = TestRepo::new();
    fixture.write("src/lib.rs", "pub fn library() {}\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    // Tree width is 36 (default), so search buttons show compact labels.
    assert!(rendered.contains(" / "));
    let file_button = app.ui_regions.file_search_button;
    assert!(file_button.width > 0);
    app.handle_mouse(mouse_down(file_button.x, file_button.y));
    assert_eq!(app.search_mode(), Some(SearchMode::Files));

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let text_mode = app.ui_regions.search_text_mode;
    app.handle_mouse(mouse_down(text_mode.x, text_mode.y));
    assert_eq!(app.search_mode(), Some(SearchMode::Text));
    for character in "library".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }

    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("Aa"));
    assert!(rendered.contains("Word"));
    assert!(rendered.contains(".*"));
    assert!(rendered.contains("Ign"));
    let clear = app.ui_regions.search_clear;
    assert!(clear.width > 0);
    app.handle_mouse(mouse_down(clear.x, clear.y));
    assert_eq!(app.search_query(), Some(""));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let close = app.ui_regions.search_close;
    app.handle_mouse(mouse_down(close.x, close.y));
    assert!(!app.search_is_active());
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset)
    );
}

#[cfg(feature = "agent-observability")]
#[test]
fn agents_scope_renders_metadata_live_and_explain_states_from_the_view_model() {
    use std::sync::Arc;

    let directory = tempfile::tempdir().unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    let (handle, endpoint) = agent_runtime_channel(8, 8);
    let workspace = WorkspaceHint::from_digest(digest(3));
    let subject = SubjectNamespace::parse("synthetic/agent").unwrap();
    let session = SessionRef::new(
        SessionKey::new(
            subject.clone(),
            InstallId::from_digest(digest(4)),
            AuthorityId::from_digest(digest(5)),
            digest(6),
        ),
        workspace.clone(),
    );
    app.attach_agent_runtime(
        AgentRuntime::from_channel(handle),
        WorkspaceSelector::new(BoundedVec::try_from_vec(vec![workspace.clone()]).unwrap()),
    )
    .unwrap();
    assert!(endpoint.try_request().is_some());
    assert!(endpoint.try_request().is_some());
    endpoint
        .complete(AgentRuntimeCompletion::MetadataLoaded {
            generation: 1,
            snapshot: MetadataSnapshot {
                workspaces: BoundedVec::new(),
                sessions: BoundedVec::try_from_vec(vec![SessionMetadata {
                    session: session.clone(),
                    observers: BoundedVec::try_from_vec(vec![
                        ObserverId::parse("synthetic/hook").unwrap(),
                    ])
                    .unwrap(),
                    observers_truncated: false,
                    discovery: SessionDiscovery::DiscoveredMidSession,
                    first_observed_at: Timestamp::from_unix_millis(1),
                    last_observed_at: Timestamp::from_unix_millis(2),
                    lifecycle_hint: SessionLifecycleHint::Open,
                    last_activity_hint: ActivityStateHint::Working,
                    last_event_kind: ObservationKindTag::Activity,
                    known_agents: BoundedVec::new(),
                    agents_truncated: false,
                    start_observed: false,
                    terminal: None,
                    generation: 1,
                    partial: true,
                    revived: false,
                }])
                .unwrap(),
                truncated: false,
                corrupt_records_ignored: 0,
            },
        })
        .unwrap();
    app.poll_background();
    app.set_tree_scope(TreeScope::Agents);

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("0/1 live"));
    assert!(rendered.contains("synthetic/agent"));
    assert!(rendered.contains("Unknown"));
    assert!(rendered.contains("metadata"));
    assert!(!rendered.contains("metadata Working"));

    let observer = ObserverId::parse("synthetic/hook").unwrap();
    let instance = ObserverInstanceId::from_digest(digest(10));
    let epoch = StreamEpoch::from_digest(digest(11));
    let claim = CapabilityClaim {
        support: CapabilitySupport::Confirmed,
        max_authority: EvidenceAuthority::Authoritative,
        provenance: EvidenceProvenance::InstrumentedHook,
        reason: BoundedText::try_new("synthetic UI").unwrap(),
        lease_backed: false,
    };
    let subjects = BoundedSet::try_from_iter([subject]).unwrap();
    let acquisition = BoundedSet::try_from_iter([AcquisitionMode::HookEvent]).unwrap();
    let capabilities = std::collections::BTreeMap::from([(EvidenceDomain::Activity, claim)]);
    let contract = InstanceContract {
        observer: observer.clone(),
        instance: instance.clone(),
        revision: ContractRevision::new(1),
        observer_version: None,
        subjects: subjects.clone(),
        acquisition: acquisition.clone(),
        capabilities: capabilities.clone(),
        snapshot_semantics: SnapshotSemantics::unsupported(),
        stream_semantics: StreamSemantics::unsupported(),
        requires_instrumentation: true,
        stability: InterfaceStability::Stable,
    };
    let template = InstanceContractTemplate {
        observer: observer.clone(),
        subjects,
        acquisition,
        capabilities,
        snapshot_semantics: SnapshotSemantics::unsupported(),
        stream_semantics: StreamSemantics::unsupported(),
        requires_instrumentation: true,
        stability: InterfaceStability::Stable,
    };
    let observation = AgentObservation {
        observed_at: Timestamp::from_unix_millis(3),
        valid_until: None,
        presence: None,
        session: Some(session),
        agent: None,
        turn: None,
        workspace: Some(workspace),
        kind: ObservationKind::Activity(ActivityOp::Set(ReportedActivityState::Working)),
        evidence: EvidenceClaim {
            support: CapabilitySupport::Confirmed,
            authority: EvidenceAuthority::Authoritative,
            provenance: EvidenceProvenance::InstrumentedHook,
        },
    };
    let mut registry = AdapterRegistry::new();
    registry
        .register(Arc::new(FakeAdapter::new(
            ObserverDescriptor::new(observer.clone(), "Synthetic", "1").unwrap(),
            template,
            DecodeOutcome::Ignore(IgnoreReason::NoObservableFact),
        )))
        .unwrap();
    let validated = registry
        .validate_envelope(
            ObservationEnvelope::Event(EventEnvelope {
                stream: StreamRef {
                    observer,
                    instance,
                    epoch,
                },
                event_id: EventId::from_digest(digest(12)),
                sequence: Some(StreamSequence::new(1)),
                op: StreamOp::Upsert(BoundedVec::try_from_vec(vec![observation]).unwrap()),
            }),
            &contract,
        )
        .unwrap();
    endpoint
        .complete(AgentRuntimeCompletion::EnvelopeReceived {
            generation: 1,
            workspace_hints: BoundedVec::new(),
            envelope: Box::new(validated),
        })
        .unwrap();
    app.poll_background();
    app.handle_key(key(KeyCode::Enter));
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    assert!(rendered.contains("1/1 live"));
    assert!(rendered.contains("Working"));
    assert!(rendered.contains("live"));
    assert!(rendered.contains("Explain"));
    assert!(rendered.contains("Authoritative"));
    assert!(rendered.contains("synthetic/hook"));
    assert!(!rendered.contains("prompt-canary"));
}

#[cfg(unix)]
#[test]
#[cfg(feature = "navigation-test-support")]
fn production_spawner_runs_framed_definition_journey() {
    run_production_spawner_framed_journey();
}

#[cfg(windows)]
#[test]
#[ignore = "run separately in Windows CI to isolate the real process journey"]
#[cfg(feature = "navigation-test-support")]
fn windows_production_spawner_runs_framed_definition_journey() {
    run_production_spawner_framed_journey();
}

#[cfg(feature = "navigation-test-support")]
fn run_production_spawner_framed_journey() {
    use std::{
        sync::{Mutex, OnceLock},
        time::{Duration, Instant},
    };

    static ENVIRONMENT_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _environment = ENVIRONMENT_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let container = tempfile::tempdir().unwrap();
    let workspace = container.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let caller_text = "caller!(); // 😀中\n";
    let target_text = "pub fn 目标😀() {}\n";
    let caller_path = workspace.join("a-caller.rs");
    let target_path = workspace.join("b-target.rs");
    fs::write(&caller_path, caller_text).unwrap();
    fs::write(&target_path, target_text).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let caller_path = caller_path.canonicalize().unwrap();
    let target_path = target_path.canonicalize().unwrap();
    let trace = container.path().join("framed.trace");
    let release = container.path().join("release-definition");
    let config = container.path().join("latte-lens.jsonc");
    let helper = PathBuf::from(env!("CARGO_BIN_EXE_latte-lens-lsp-test-helper"))
        .canonicalize()
        .unwrap();
    let config_value = serde_json::json!({
        "code_navigation": {
            "enabled": true,
            "languages": {
                "rust": {
                    "enabled": true,
                    "engine": {
                        "type": "language_server",
                        "command": [helper, "framed-lsp"]
                    }
                }
            }
        }
    });
    fs::write(&config, serde_json::to_vec(&config_value).unwrap()).unwrap();
    let config = config.canonicalize().unwrap();

    let root_uri = url::Url::from_file_path(&workspace).unwrap().to_string();
    let caller_uri = url::Url::from_file_path(&caller_path).unwrap().to_string();
    let target_uri = url::Url::from_file_path(&target_path).unwrap().to_string();
    set_test_env("LATTELENS_CONFIG", config.as_os_str());
    set_test_env("LATTELENS_TEST_HELPER_MODE", "framed-lsp");
    set_test_env("LATTELENS_TEST_ROOT_URI", &root_uri);
    set_test_env("LATTELENS_TEST_CALLER_URI", &caller_uri);
    set_test_env("LATTELENS_TEST_TARGET_URI", &target_uri);
    set_test_env("LATTELENS_TEST_CALLER_TEXT", caller_text);
    set_test_env("LATTELENS_TEST_TRACE", trace.as_os_str());
    set_test_env("LATTELENS_TEST_RELEASE", release.as_os_str());

    let loaded = NavigationSettings::load_user_config(&workspace);
    assert!(loaded.warning.is_none(), "{:?}", loaded.warning);
    assert!(loaded.settings.is_enabled());
    let mut app = App::with_options(
        workspace.clone(),
        PreviewRegistry::with_builtins(),
        AppOptions {
            navigation: loaded.settings,
            navigation_config_warning: loaded.warning,
            initial_file: None,
        },
    )
    .unwrap();
    settle(&mut app);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-caller.rs"))
    );
    assert_eq!(app.tab().content.lines, [caller_text.trim_end()]);

    app.handle_key(key(KeyCode::Char('l')));
    app.handle_key(modified_key(KeyCode::Char('d'), KeyModifiers::CONTROL));

    wait_until(Duration::from_secs(5), || {
        app.poll_background();
        trace_contains(&trace, "definition-received")
    });
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("a-caller.rs"))
    );
    assert_eq!(app.tab().content.lines, [caller_text.trim_end()]);

    fs::write(&release, b"go").unwrap();
    let target_deadline = Instant::now() + Duration::from_secs(5);
    while {
        app.poll_background();
        app.selected_relative_path() != Some(PathBuf::from("b-target.rs"))
            || app.tab().content.lines != [target_text.trim_end()]
    } {
        if Instant::now() >= target_deadline {
            let backend = TestBackend::new(120, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
            let rendered: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            panic!(
                "target did not commit; selected={:?}, content={:?}, ui={rendered}",
                app.selected_relative_path(),
                app.tab().content.lines
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(app.focused_pane, FocusPane::Content);

    let probe = app.navigation_test_probe();
    let drop_started = Instant::now();
    drop(app);
    assert!(drop_started.elapsed() < Duration::from_secs(4));
    wait_until(Duration::from_secs(2), || {
        trace_contains(&trace, "orderly-exit")
    });
    let report = probe.snapshot();
    assert_eq!(report.sessions_cleaned, 1);
    assert_eq!(report.clean_exits, 1);
    assert_eq!(report.forced_tree_cleanups, 0);
    assert_eq!(report.direct_children_reaped, 1);
    assert_eq!(report.io_threads_joined, 3);
    assert_eq!(report.process_owners_dropped, 1);

    for key in [
        "LATTELENS_CONFIG",
        "LATTELENS_TEST_HELPER_MODE",
        "LATTELENS_TEST_ROOT_URI",
        "LATTELENS_TEST_CALLER_URI",
        "LATTELENS_TEST_TARGET_URI",
        "LATTELENS_TEST_CALLER_TEXT",
        "LATTELENS_TEST_TRACE",
        "LATTELENS_TEST_RELEASE",
    ] {
        remove_test_env(key);
    }
}

#[cfg(unix)]
#[test]
fn y_key_copies_real_path_for_symlink_in_all_files() {
    use std::os::unix::fs::symlink;

    let parent = tempfile::tempdir().unwrap();
    let workspace = parent.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("real-target.txt");
    fs::write(&target, "real content\n").unwrap();
    symlink(&target, workspace.join("a-link.txt")).unwrap();

    let mut app = ready_app(workspace).unwrap();
    assert_eq!(app.tree_scope, TreeScope::AllFiles);

    app.handle_key(key(KeyCode::Char('Y')));

    let status = app
        .clipboard_status
        .as_deref()
        .expect("clipboard_status is set after Y");
    assert!(
        status.starts_with("Copied real path: "),
        "unexpected status: {status}"
    );
    assert!(
        status.contains("real-target.txt"),
        "status should contain real target: {status}"
    );
}

#[test]
fn y_key_without_selection_shows_guidance() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("helper.rs"), "fn h() {}\n").unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();

    // Clear selection.
    app.tab_mut().tree_state.select(None);
    app.handle_key(key(KeyCode::Char('y')));

    assert_eq!(
        app.clipboard_status.as_deref(),
        Some("Select a file or directory to copy its path")
    );
}

// ── Tab shell tests ──────────────────────────────────────────────────────────

#[test]
fn tab_bar_renders_open_tabs_and_new_tab_button() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "a\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.open_tab(TabKind::Review);
    settle(&mut app);

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    // Tab bar should contain the tab titles and the "+" button.
    assert!(rendered.contains('+'));
    // The active tab should be highlighted.
    assert!(app.ui_regions.tab_bar.width > 0);
    assert!(app.ui_regions.new_tab_button.width > 0);
}

#[test]
fn new_tab_menu_opens_closes_and_submits_templates() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "a\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Ctrl+N opens the menu.
    app.handle_key(modified_key(KeyCode::Char('n'), KeyModifiers::CONTROL));
    assert!(app.new_tab_menu.is_some());

    // Esc closes it.
    app.handle_key(key(KeyCode::Esc));
    assert!(app.new_tab_menu.is_none());

    // Open again and submit the first template (Files).
    app.handle_key(modified_key(KeyCode::Char('n'), KeyModifiers::CONTROL));
    assert!(app.new_tab_menu.is_some());
    let tab_count = app.tabs().len();
    app.handle_key(key(KeyCode::Enter));
    assert!(app.new_tab_menu.is_none());
    assert_eq!(app.tabs().len(), tab_count + 1);
}

#[test]
fn multi_tab_open_close_and_switch() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "a\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Start with one tab.
    assert_eq!(app.tabs().len(), 1);
    let first_id = app.active_tab_id();

    // Open a Review tab.
    let review_id = app.open_tab(TabKind::Review).unwrap();
    settle(&mut app);
    assert_eq!(app.tabs().len(), 2);
    assert_eq!(app.active_tab_id(), review_id);

    // Tab cycles forward.
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.active_tab_id(), first_id);

    // Shift+Tab cycles backward.
    app.handle_key(modified_key(KeyCode::Tab, KeyModifiers::SHIFT));
    assert_eq!(app.active_tab_id(), review_id);

    // Number keys switch to the Nth tab.
    app.handle_key(key(KeyCode::Char('1')));
    assert_eq!(app.active_tab_id(), first_id);

    // Ctrl+W closes the active tab.
    app.handle_key(modified_key(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(app.tabs().len(), 1);
    assert_eq!(app.active_tab_id(), review_id);

    // Last tab cannot be closed.
    app.handle_key(modified_key(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(app.tabs().len(), 1);
}

#[test]
fn tab_state_isolation_preserves_selection_and_scroll() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "a\n");
    fixture.write("b.txt", "b\n");
    fixture.write("c.txt", "c\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Select "b.txt" in the Files tab.
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("b.txt")));

    // Open a Review tab and switch back.
    app.open_tab(TabKind::Review);
    settle(&mut app);
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.active_tab_id(), app.tabs()[0].id);

    // The Files tab should still have "b.txt" selected.
    assert_eq!(app.selected_relative_path(), Some(PathBuf::from("b.txt")));
}

#[test]
fn tab_soft_cap_rejects_new_tabs_at_limit() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "a\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Open tabs until the cap.
    for _ in 1..latte_lens::app::MAX_OPEN_TABS {
        assert!(app.open_tab(TabKind::Files).is_some());
    }
    assert_eq!(app.tabs().len(), latte_lens::app::MAX_OPEN_TABS);

    // The next open is rejected with an error message.
    let result = app.open_tab(TabKind::Files);
    assert!(result.is_none());
    assert!(app.last_error.is_some());
    assert_eq!(app.tabs().len(), latte_lens::app::MAX_OPEN_TABS);
}

#[test]
fn tab_palette_filters_and_switches_tabs() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "a\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.open_tab(TabKind::Review);
    settle(&mut app);

    // Ctrl+P opens the palette.
    app.handle_key(modified_key(KeyCode::Char('p'), KeyModifiers::CONTROL));
    assert!(app.tab_palette.is_some());

    // Type a query to filter.
    app.handle_key(key(KeyCode::Char('r')));
    let palette = app.tab_palette.as_ref().unwrap();
    assert!(!palette.items.is_empty());

    // Esc closes the palette.
    app.handle_key(key(KeyCode::Esc));
    assert!(app.tab_palette.is_none());
}

#[test]
fn search_tab_opens_text_search_popup() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "hello world\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Opening a Search tab bridges to the text search popup.
    app.open_tab(TabKind::Search);
    assert_eq!(app.search_mode(), Some(SearchMode::Text));
}

#[test]
fn same_scope_tab_activation_populates_projection() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "hello\n");
    fixture.write("b.txt", "world\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Opening a second Files tab from a Files tab must populate the new
    // tab's projection instead of leaving it empty.
    let first_tab = app.active_tab_id();
    let second_tab = app.open_tab(TabKind::Files).expect("second Files tab");
    assert_ne!(first_tab, second_tab);
    assert!(
        !app.tab().files().visible_rows.is_empty(),
        "new same-scope tab must have populated visible_rows"
    );

    // Switching back to the first tab also keeps its projection populated.
    app.activate_tab(first_tab);
    assert!(
        !app.tab().files().visible_rows.is_empty(),
        "first tab projection must remain populated"
    );
}

#[test]
fn content_completion_binds_to_requesting_tab() {
    let fixture = TestRepo::new();
    fixture.write("a.txt", "alpha\n");
    fixture.write("b.txt", "beta\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    let tab_a = app.active_tab_id();
    let tab_b = app.open_tab(TabKind::Files).expect("second Files tab");

    // Each tab gets its own content state when opened. Tab B's content
    // must not be the same instance as tab A's.
    app.activate_tab(tab_a);
    let tab_a_lines = app.tab().content.lines.clone();
    app.activate_tab(tab_b);
    let tab_b_lines = app.tab().content.lines.clone();
    // Both tabs may show default content, but they must be independent copies.
    // Switching back to tab A must preserve its content.
    app.activate_tab(tab_a);
    assert_eq!(app.tab().content.lines, tab_a_lines);
    app.activate_tab(tab_b);
    assert_eq!(app.tab().content.lines, tab_b_lines);
}

#[cfg(feature = "navigation-test-support")]
fn trace_contains(path: &Path, marker: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|contents| contents.lines().any(|line| line == marker))
}

#[cfg(feature = "navigation-test-support")]
fn wait_until(timeout: std::time::Duration, mut predicate: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + timeout;
    while !predicate() {
        if std::time::Instant::now() >= deadline {
            let trace = std::env::var_os("LATTELENS_TEST_TRACE")
                .and_then(|path| fs::read_to_string(path).ok())
                .unwrap_or_else(|| "<no helper trace>".to_owned());
            panic!("timed out after {timeout:?}; helper trace:\n{trace}");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(feature = "navigation-test-support")]
fn set_test_env(key: &str, value: impl AsRef<std::ffi::OsStr>) {
    // SAFETY: the real-spawner tests serialize their environment mutation and
    // legacy App constructors never read this explicit configuration variable.
    unsafe { std::env::set_var(key, value) };
}

#[cfg(feature = "navigation-test-support")]
fn remove_test_env(key: &str) {
    // SAFETY: paired with the serialized test-only mutation above.
    unsafe { std::env::remove_var(key) };
}

#[test]
fn set_tab_root_filters_tree_to_subdirectory_and_reset_restores() {
    let fixture = TestRepo::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.write("src/lib.rs", "pub fn lib() {}\n");
    fixture.write("docs/readme.md", "# docs\n");
    fixture.write("top.txt", "top\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // Expand src so its children are loaded.
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(visible_paths(&app).contains(&PathBuf::from("src/main.rs")));

    // Set the tab root to src via the context menu action.
    app.set_tab_root_for_test(PathBuf::from("src"));
    assert_eq!(
        visible_paths(&app),
        [PathBuf::from("src/lib.rs"), PathBuf::from("src/main.rs")]
    );
    assert_eq!(app.tab().title, "src");
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("src/lib.rs"))
    );

    // Reset restores the full tree. "src" stays expanded from the view-root
    // implicit expansion; "docs" follows the collapsed default.
    app.reset_tab_root_for_test();
    assert_eq!(
        visible_paths(&app),
        [
            PathBuf::from("docs"),
            PathBuf::from("src"),
            PathBuf::from("src/lib.rs"),
            PathBuf::from("src/main.rs"),
            PathBuf::from("top.txt"),
        ]
    );
    assert_ne!(app.tab().title, "src");
}

#[test]
fn tab_root_up_walks_to_parent_and_workspace_root() {
    let fixture = TestRepo::new();
    fixture.write("src/deep/main.rs", "fn main() {}\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();

    // src defaults to collapsed; expand it, then navigate to src/deep and
    // expand it.
    app.handle_key(key(KeyCode::Enter)); // expand src
    settle(&mut app);
    app.handle_key(key(KeyCode::Down)); // src → src/deep
    app.handle_key(key(KeyCode::Enter)); // expand src/deep
    settle(&mut app);

    app.set_tab_root_for_test(PathBuf::from("src/deep"));
    assert_eq!(visible_paths(&app), [PathBuf::from("src/deep/main.rs")]);

    // Backspace (no type-ahead active) walks up to src.
    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(
        visible_paths(&app),
        [PathBuf::from("src/deep"), PathBuf::from("src/deep/main.rs")]
    );
    assert_eq!(app.tab().title, "src");

    // Backspace again walks up to the workspace root.
    app.handle_key(key(KeyCode::Backspace));
    assert!(visible_paths(&app).contains(&PathBuf::from("src")));
    assert!(
        visible_paths(&app).contains(&PathBuf::from("top.txt")) || visible_paths(&app).len() > 2
    );
}

#[test]
fn tree_breadcrumb_ellipsis_acts_as_up_one_level_button() {
    let fixture = TestRepo::new();
    fixture.write("alpha/beta/file.txt", "fixture\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_side(TreeSide::Left);

    // Re-root to a depth-2 directory; startup enumerates the first two path
    // components, so `alpha/beta` is already present in the tree.
    app.set_tab_root_for_test(PathBuf::from("alpha/beta"));
    settle(&mut app);
    assert_eq!(
        app.tab().files().view_root,
        Some(PathBuf::from("alpha/beta"))
    );

    // Render on a terminal narrow enough that the parent segments are
    // squeezed into the `…` ellipsis.
    let backend = TestBackend::new(60, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    // The ellipsis must be an active "up one level" button.
    let up = app.ui_regions.tree_root_up_button;
    assert!(
        up.width > 0,
        "ellipsis up button should be active when parent segments are squeezed out"
    );

    // Clicking it walks the view root up one level.
    app.handle_mouse(mouse_down(up.x, up.y));
    assert_eq!(app.tab().files().view_root, Some(PathBuf::from("alpha")));
}

#[test]
fn tree_breadcrumb_has_no_up_button_when_path_fits() {
    let fixture = TestRepo::new();
    fixture.write("alpha/beta/file.txt", "fixture\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_side(TreeSide::Left);

    // Re-root to a shallow directory whose breadcrumb (`⌂ / alpha`) fits
    // even in the capped 36-column tree header.
    app.set_tab_root_for_test(PathBuf::from("alpha"));
    settle(&mut app);

    let backend = TestBackend::new(200, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    assert_eq!(
        app.ui_regions.tree_root_up_button.width, 0,
        "ellipsis up button must be inactive when the full breadcrumb fits"
    );
    // The `⌂` home segment remains clickable instead (empty path = root).
    assert!(
        app.ui_regions
            .tree_breadcrumbs
            .iter()
            .any(|(path, _)| path.as_os_str().is_empty())
    );
}

#[test]
fn copy_relative_path_uses_view_root_when_re_rooted() {
    let fixture = TestRepo::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    // src defaults to collapsed; expand it, then navigate to src/main.rs.
    app.handle_key(key(KeyCode::Enter)); // expand src
    settle(&mut app);
    app.handle_key(key(KeyCode::Down)); // src → src/main.rs
    settle(&mut app);

    // Select src/main.rs and copy its relative path at the workspace root.
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Char('y')));
    let expected_root_relative = Path::new("src").join("main.rs").display().to_string();
    assert!(
        app.clipboard_status
            .as_deref()
            .is_some_and(|status| status.contains(&expected_root_relative)),
        "expected clipboard status to contain {expected_root_relative}, got {:?}",
        app.clipboard_status
    );

    // Re-root to src, then copy: the path is now relative to src.
    app.set_tab_root_for_test(PathBuf::from("src"));
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Char('y')));
    let status = app.clipboard_status.as_deref().unwrap();
    let src_prefix = format!("src{}", std::path::MAIN_SEPARATOR);
    assert!(
        status.contains("main.rs") && !status.contains(&src_prefix),
        "expected view-root-relative path, got {status}"
    );
}

#[test]
fn alt_click_on_directory_sets_tab_root() {
    let fixture = TestRepo::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.write("top.txt", "top\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    let tree_x = app.ui_regions.tree_inner.x;
    let tree_y = app.ui_regions.tree_inner.y;
    // Alt+click on the "src" directory row re-roots the tab.
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: tree_x,
        row: tree_y,
        modifiers: KeyModifiers::ALT,
    });
    settle(&mut app);
    assert_eq!(visible_paths(&app), [PathBuf::from("src/main.rs")]);
    assert_eq!(app.tab().title, "src");
}

#[test]
fn deleted_view_root_resets_to_workspace_after_refresh() {
    let fixture = TestRepo::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);

    app.set_tab_root_for_test(PathBuf::from("src"));
    assert_eq!(app.tab().title, "src");

    // Delete the view root directory, then refresh.
    fs::remove_dir_all(fixture.root().join("src")).unwrap();
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);

    assert_eq!(app.tab().files().view_root, None);
    assert!(
        app.clipboard_status
            .as_deref()
            .is_some_and(|status| status.contains("reset to workspace"))
    );
}

#[test]
fn search_reveal_outside_view_root_resets_view_root() {
    let fixture = TestRepo::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.write("other.txt", "other\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);

    app.set_tab_root_for_test(PathBuf::from("src"));
    settle(&mut app);
    assert_eq!(app.tab().files().view_root, Some(PathBuf::from("src")));

    // Revealing a file outside the view root resets it.
    app.reveal_all_files_selection_for_test(PathBuf::from("other.txt"));
    assert_eq!(app.tab().files().view_root, None);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("other.txt"))
    );
}

#[cfg(unix)]
#[test]
fn symlink_directory_cannot_be_tab_root() {
    use std::os::unix::fs::symlink;
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("file.txt"), "content\n").unwrap();
    symlink(outside.path(), workspace.path().join("linkdir")).unwrap();

    let mut app = ready_app(workspace.path().to_path_buf()).unwrap();
    let before = visible_paths(&app);
    // Attempting to set a symlink directory as tab root is a no-op.
    app.set_tab_root_for_test(PathBuf::from("linkdir"));
    assert_eq!(app.tab().files().view_root, None);
    assert_eq!(visible_paths(&app), before);
}

#[test]
fn new_files_tab_defaults_to_workspace_root() {
    let fixture = TestRepo::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.commit_all("initial");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    app.set_tab_root_for_test(PathBuf::from("src"));
    assert_eq!(app.tab().files().view_root, Some(PathBuf::from("src")));

    // A new Files tab starts at the workspace root.
    app.open_tab(TabKind::Files);
    assert_eq!(app.tab().files().view_root, None);
    assert!(visible_paths(&app).contains(&PathBuf::from("src")));
}

// ===========================================================================
// Single-file startup (`latte-lens path/to/file`) integration tests
// ===========================================================================

/// 构造带启动选项的 app：树在左、可见，不强制焦点（保留启动行为）。
fn ready_app_with_options(path: PathBuf, options: AppOptions) -> anyhow::Result<App> {
    let mut app = App::with_options(path, PreviewRegistry::with_builtins(), options)?;
    app.set_tree_side(TreeSide::Left);
    app.set_tree_hidden(false);
    settle(&mut app);
    Ok(app)
}

#[test]
fn single_file_startup_shows_only_that_file_and_loads_preview() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("AGENTS.md");
    fs::write(&file, "hello latte\n").unwrap();
    fs::write(directory.path().join("other.txt"), "other\n").unwrap();

    let app = ready_app_with_options(
        directory.path().to_path_buf(),
        AppOptions {
            initial_file: Some(file.canonicalize().unwrap()),
            ..AppOptions::default()
        },
    )
    .unwrap();

    // 视图里只有这一个文件，且预览已加载。
    assert_eq!(visible_paths(&app), [PathBuf::from("AGENTS.md")]);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("AGENTS.md"))
    );
    assert_eq!(app.tab().title, "AGENTS.md");
    assert_eq!(app.tab().content.lines, ["hello latte"]);
    // 类似编辑器打开文件：焦点落在内容面板。
    assert_eq!(app.focused_pane, FocusPane::Content);
}

#[test]
fn single_file_startup_reveals_nested_file_and_loads_preview() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("docs/design")).unwrap();
    let file = directory.path().join("docs/design/spec.md");
    fs::write(&file, "spec body\n").unwrap();

    let app = ready_app_with_options(
        directory.path().to_path_buf(),
        AppOptions {
            initial_file: Some(file.canonicalize().unwrap()),
            ..AppOptions::default()
        },
    )
    .unwrap();

    // 深层文件通过懒加载 reveal 后成为唯一可见行。
    assert_eq!(visible_paths(&app), [PathBuf::from("docs/design/spec.md")]);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("docs/design/spec.md"))
    );
    assert_eq!(app.tab().title, "spec.md");
    assert_eq!(app.tab().content.lines, ["spec body"]);
}

#[test]
fn single_file_view_backspace_browses_containing_directory() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("docs")).unwrap();
    let file = directory.path().join("docs/spec.md");
    fs::write(&file, "spec\n").unwrap();
    fs::write(directory.path().join("docs/other.txt"), "other\n").unwrap();

    let mut app = ready_app_with_options(
        directory.path().to_path_buf(),
        AppOptions {
            initial_file: Some(file.canonicalize().unwrap()),
            ..AppOptions::default()
        },
    )
    .unwrap();
    assert_eq!(visible_paths(&app), [PathBuf::from("docs/spec.md")]);

    // Backspace（树焦点）退出 single-file 模式，浏览所在目录。
    app.handle_key(key(KeyCode::Char('h')));
    app.handle_key(key(KeyCode::Backspace));
    settle(&mut app);

    assert_eq!(app.tab().files().single_file, None);
    assert_eq!(app.tab().files().view_root, Some(PathBuf::from("docs")));
    assert_eq!(app.tab().title, "docs");
    let mut paths = visible_paths(&app);
    paths.sort();
    assert_eq!(
        paths,
        [
            PathBuf::from("docs/other.txt"),
            PathBuf::from("docs/spec.md")
        ]
    );
}

#[test]
fn revealing_a_different_file_leaves_single_file_view() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("AGENTS.md");
    fs::write(&file, "hello latte\n").unwrap();
    fs::write(directory.path().join("other.txt"), "other\n").unwrap();

    let mut app = ready_app_with_options(
        directory.path().to_path_buf(),
        AppOptions {
            initial_file: Some(file.canonicalize().unwrap()),
            ..AppOptions::default()
        },
    )
    .unwrap();

    // Ctrl+P / 搜索 reveal 其他文件时，视图放宽为完整目录树。
    app.reveal_all_files_selection_for_test(PathBuf::from("other.txt"));
    assert_eq!(app.tab().files().single_file, None);
    assert_eq!(
        app.selected_relative_path(),
        Some(PathBuf::from("other.txt"))
    );
}

#[test]
fn deleted_single_file_resets_to_workspace_after_refresh() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("AGENTS.md");
    fs::write(&file, "hello latte\n").unwrap();

    let mut app = ready_app_with_options(
        directory.path().to_path_buf(),
        AppOptions {
            initial_file: Some(file.canonicalize().unwrap()),
            ..AppOptions::default()
        },
    )
    .unwrap();
    assert_eq!(visible_paths(&app), [PathBuf::from("AGENTS.md")]);

    fs::remove_file(&file).unwrap();
    app.handle_key(key(KeyCode::Char('r')));
    settle(&mut app);

    assert_eq!(app.tab().files().single_file, None);
    assert!(
        app.clipboard_status
            .as_deref()
            .is_some_and(|status| status.contains("no longer exists"))
    );
}

#[test]
fn single_file_view_supports_edit_mode_and_atomic_save() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("notes.txt");
    fs::write(&file, "hello\n").unwrap();

    let mut app = ready_app_with_options(
        directory.path().to_path_buf(),
        AppOptions {
            initial_file: Some(file.canonicalize().unwrap()),
            ..AppOptions::default()
        },
    )
    .unwrap();

    // 启动即聚焦 Content：直接进入编辑、修改、原子保存。
    app.handle_key(key(KeyCode::Char('i')));
    assert!(app.edit_is_active(), "i should enter edit mode");
    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Char('!')));
    app.handle_key(modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(!app.edit_is_dirty(), "edit should not be dirty after save");
    assert_eq!(fs::read_to_string(&file).unwrap(), "hello!\n");
}

// ===========================================================================
// Edit mode integration tests
// ===========================================================================

/// 创建一个含文本文件的临时目录，返回 (directory, file_path)。
fn edit_fixture(content: &str) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let file_path = directory.path().join("edit.txt");
    fs::write(&file_path, content).unwrap();
    (directory, file_path)
}

/// 准备好编辑模式的 app：选中文本文件、Content 焦点、按 i 进入编辑。
fn ready_edit_app(content: &str) -> (tempfile::TempDir, App) {
    let (directory, _) = edit_fixture(content);
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    // 选中第一个文件并聚焦 Content
    app.handle_key(key(KeyCode::Char('l')));
    assert_eq!(app.focused_pane, FocusPane::Content);
    // 进入编辑模式
    app.handle_key(key(KeyCode::Char('i')));
    assert!(
        app.edit_is_active(),
        "edit mode should be active after pressing i"
    );
    (directory, app)
}

#[test]
fn edit_mode_enters_with_i_key() {
    let (_dir, app) = ready_edit_app("hello\nworld\n");
    assert_eq!(app.edit_caret_position(), Some((0, 0)));
    assert!(!app.edit_is_dirty());
    // 完整文件应已换入 content.lines（尾部换行保留空尾行，与编辑器一致）
    assert_eq!(app.tab().content.lines, vec!["hello", "world", ""]);
}

#[test]
fn edit_mode_inserts_character_at_caret() {
    let (_dir, mut app) = ready_edit_app("hello\n");
    // 移到行尾
    app.handle_key(key(KeyCode::End));
    // 插入字符
    app.handle_key(key(KeyCode::Char('!')));
    assert_eq!(app.tab().content.lines[0], "hello!");
    assert!(app.edit_is_dirty());
}

#[test]
fn edit_mode_backspace_removes_character() {
    let (_dir, mut app) = ready_edit_app("hello\n");
    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(app.tab().content.lines[0], "hell");
}

#[test]
fn edit_mode_enter_inserts_newline() {
    let (_dir, mut app) = ready_edit_app("hello\n");
    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Char('w')));
    assert_eq!(app.tab().content.lines, vec!["hello", "w", ""]);
}

#[test]
fn edit_mode_undo_redo_via_ctrl_z_y() {
    let (_dir, mut app) = ready_edit_app("hello\n");
    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Char('!')));
    assert_eq!(app.tab().content.lines[0], "hello!");

    // undo
    app.handle_key(modified_key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert_eq!(app.tab().content.lines[0], "hello");

    // redo
    app.handle_key(modified_key(KeyCode::Char('y'), KeyModifiers::CONTROL));
    assert_eq!(app.tab().content.lines[0], "hello!");
}

#[test]
fn edit_mode_save_writes_file_to_disk() {
    let (dir, mut app) = ready_edit_app("hello\n");
    let file_path = dir.path().join("edit.txt");

    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Char('!')));
    // Ctrl+S 保存（不退出编辑模式）
    app.handle_key(modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL));

    // 保存后应留在编辑模式
    assert!(
        app.edit_is_active(),
        "edit mode should stay active after save"
    );
    assert!(!app.edit_is_dirty(), "edit should not be dirty after save");
    // 文件内容应已写入
    let saved = fs::read_to_string(&file_path).unwrap();
    assert_eq!(saved, "hello!\n");

    // Esc 退出（已保存，直接退出，无需确认）
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.edit_is_active(), "Esc should exit after save");
}

#[test]
fn edit_mode_esc_exits_when_not_dirty() {
    let (_dir, mut app) = ready_edit_app("hello\n");
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.edit_is_active());
}

#[test]
fn edit_mode_esc_requires_confirmation_when_dirty() {
    let (_dir, mut app) = ready_edit_app("hello\n");
    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Char('!')));

    // 第一次 Esc：进入确认状态，不退出
    app.handle_key(key(KeyCode::Esc));
    assert!(app.edit_is_active(), "first Esc should not exit when dirty");

    // 第二次 Esc：放弃修改并退出
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.edit_is_active());
    // 内容应恢复为原始预览
    assert_eq!(app.tab().content.lines, vec!["hello"]);
}

#[test]
fn edit_mode_close_tab_blocked_when_dirty() {
    let (_dir, mut app) = ready_edit_app("hello\n");
    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Char('!')));

    let tab_count = app.tabs().len();
    app.handle_key(modified_key(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(
        app.tabs().len(),
        tab_count,
        "Ctrl+W should be blocked when edit session is dirty"
    );
}

#[test]
fn edit_mode_mouse_click_positions_caret() {
    let (_dir, mut app) = ready_edit_app("hello\n");
    // 渲染一帧以填充 ui_regions
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    // 点击第 0 行第 3 个字符位置（gutter 后）
    let gutter = app.content_gutter_width() as u16;
    let x = app.ui_regions.content_inner.x + gutter + 3;
    let y = app.ui_regions.content_inner.y;
    app.handle_mouse(mouse_down(x, y));
    let (line, byte) = app.edit_caret_position().expect("edit still active");
    assert_eq!(line, 0);
    // 点击第 3 列，caret 应落在第 3 个字节附近
    assert!(
        byte <= 3,
        "caret byte should be at or near click position, got {byte}"
    );
}

#[test]
fn edit_mode_mouse_drag_selects_range() {
    let (_dir, mut app) = ready_edit_app("hello world\n");
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let gutter = app.content_gutter_width() as u16;
    let x0 = app.ui_regions.content_inner.x + gutter;
    let y = app.ui_regions.content_inner.y;

    // Down 在第 1 列，Drag 到第 5 列，Up
    app.handle_mouse(mouse_down(x0 + 1, y));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), x0 + 5, y));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x0 + 5, y));

    let range = app
        .edit_selection_range(0)
        .expect("drag should create a selection");
    assert_eq!(range, 1..5);
}

#[test]
fn edit_mode_mouse_double_click_selects_word() {
    let (_dir, mut app) = ready_edit_app("hello world\n");
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let gutter = app.content_gutter_width() as u16;
    // 点击 "hello" 中间（第 2 列）
    let x = app.ui_regions.content_inner.x + gutter + 2;
    let y = app.ui_regions.content_inner.y;

    // 400ms 内同位置双击
    app.handle_mouse(mouse_down(x, y));
    app.handle_mouse(mouse_down(x, y));

    let range = app
        .edit_selection_range(0)
        .expect("double-click should select the word");
    assert_eq!(range, 0..5, "should select 'hello'");
}

#[test]
fn edit_mode_loads_full_file_beyond_preview_truncation() {
    // 预览截断上限为 10000 行；编辑模式必须独立读入完整文件。
    let directory = tempfile::tempdir().unwrap();
    let file_path = directory.path().join("long.txt");
    let mut content = String::new();
    for i in 0..10005 {
        use std::fmt::Write;
        writeln!(content, "line {i}").unwrap();
    }
    fs::write(&file_path, &content).unwrap();

    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    app.handle_key(key(KeyCode::Char('l')));
    // 预览应被截断（10000 行 + 哨兵行）
    assert!(
        app.tab().content.lines.len() <= 10001,
        "preview should be truncated, got {} lines",
        app.tab().content.lines.len()
    );

    // 进入编辑模式：完整文件换入
    app.handle_key(key(KeyCode::Char('i')));
    assert!(app.edit_is_active());
    assert_eq!(
        app.tab().content.lines.len(),
        10006, // 10005 行内容 + 尾部换行产生的空尾行
        "edit mode should load the full untruncated file"
    );
    assert_eq!(app.tab().content.lines[0], "line 0");
    assert_eq!(app.tab().content.lines[10004], "line 10004");
}

#[test]
fn edit_mode_footer_shows_edit_hints() {
    let (_dir, mut app) = ready_edit_app("hello\n");
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let rendered = format!("{:?}", terminal.backend().buffer());
    // footer 应包含编辑模式提示
    assert!(
        rendered.contains("EDIT") || rendered.contains("Esc"),
        "footer should show edit mode hints, got: {}",
        rendered
            .lines()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn edit_mode_ctrl_arrows_word_navigation() {
    let (_dir, mut app) = ready_edit_app("hello world foo bar\n");
    // Ctrl+Right 跳到下一个词开头
    app.handle_key(modified_key(KeyCode::Right, KeyModifiers::CONTROL));
    assert_eq!(app.edit_caret_position(), Some((0, 6)));
    app.handle_key(modified_key(KeyCode::Right, KeyModifiers::CONTROL));
    assert_eq!(app.edit_caret_position(), Some((0, 12)));
    // Ctrl+Left 跳回上一个词开头
    app.handle_key(modified_key(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(app.edit_caret_position(), Some((0, 6)));
}

#[test]
fn edit_mode_ctrl_home_end_document_navigation() {
    let (_dir, mut app) = ready_edit_app("first\nsecond\nthird\n");
    // 移到文档末尾
    app.handle_key(modified_key(KeyCode::End, KeyModifiers::CONTROL));
    assert_eq!(app.edit_caret_position(), Some((3, 0)));
    // 移到文档开头
    app.handle_key(modified_key(KeyCode::Home, KeyModifiers::CONTROL));
    assert_eq!(app.edit_caret_position(), Some((0, 0)));
}

#[test]
fn edit_mode_ctrl_a_selects_all() {
    let (_dir, mut app) = ready_edit_app("hello\nworld\n");
    app.handle_key(modified_key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    let sel = app.edit_selection_range(0).unwrap();
    assert_eq!(sel, 0..5);
    let sel2 = app.edit_selection_range(1).unwrap();
    assert_eq!(sel2, 0..5);
}

#[test]
fn edit_mode_tab_indents_line() {
    let (_dir, mut app) = ready_edit_app("hello\n");
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.tab().content.lines[0], "\thello");
    assert!(app.edit_is_dirty());
}

#[test]
fn edit_mode_shift_tab_outdents_line() {
    let (_dir, mut app) = ready_edit_app("\thello\n");
    app.handle_key(modified_key(KeyCode::Tab, KeyModifiers::SHIFT));
    assert_eq!(app.tab().content.lines[0], "hello");
}

#[test]
fn edit_mode_tab_indents_selected_lines() {
    let (_dir, mut app) = ready_edit_app("aaa\nbbb\nccc\n");
    // 选中前两行
    app.handle_key(modified_key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    // 缩小选区到两行（用 Shift+Down 不行，直接用 Ctrl+A 后 Tab）
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.tab().content.lines[0], "\taaa");
    assert_eq!(app.tab().content.lines[1], "\tbbb");
    assert_eq!(app.tab().content.lines[2], "\tccc");
}

#[test]
fn edit_mode_ctrl_c_copies_selection() {
    let (_dir, mut app) = ready_edit_app("hello world\n");
    // 选中 "hello"
    app.handle_key(modified_key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    // 全选后 Ctrl+C
    app.handle_key(modified_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    // 剪贴板状态应显示复制了字符
    assert!(
        app.clipboard_status
            .as_deref()
            .is_some_and(|s| s.contains("Copied")),
        "clipboard status should show copied, got {:?}",
        app.clipboard_status
    );
}

#[test]
fn edit_mode_ctrl_x_cuts_selection() {
    let (_dir, mut app) = ready_edit_app("hello world\n");
    // 全选
    app.handle_key(modified_key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    // Ctrl+X 剪切
    app.handle_key(modified_key(KeyCode::Char('x'), KeyModifiers::CONTROL));
    // 内容应被删除（多行选区合并为一行空行）
    assert_eq!(app.tab().content.lines, vec![""]);
    assert!(app.edit_is_dirty());
    // 剪贴板状态应显示剪切了字符
    assert!(
        app.clipboard_status
            .as_deref()
            .is_some_and(|s| s.contains("Cut")),
        "clipboard status should show cut, got {:?}",
        app.clipboard_status
    );
}

#[test]
fn edit_mode_ctrl_f_finds_text() {
    let (_dir, mut app) = ready_edit_app("hello world\nhello there\n");
    // Ctrl+F 打开查找
    app.handle_key(modified_key(KeyCode::Char('f'), KeyModifiers::CONTROL));
    assert!(
        app.preview_find_is_active(),
        "find should be active after Ctrl+F"
    );
    // 输入查找词
    app.handle_key(key(KeyCode::Char('h')));
    app.handle_key(key(KeyCode::Char('e')));
    app.handle_key(key(KeyCode::Char('l')));
    app.handle_key(key(KeyCode::Char('l')));
    app.handle_key(key(KeyCode::Char('o')));
    // Enter 跳转到下一个匹配（第二个 "hello"）
    app.handle_key(key(KeyCode::Enter));
    // caret 应在第二个 "hello" 的末尾
    assert_eq!(app.edit_caret_position(), Some((1, 5)));
    // Esc 关闭查找，回到编辑模式
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.preview_find_is_active());
    assert!(
        app.edit_is_active(),
        "should still be in edit mode after find close"
    );
}

#[test]
fn edit_mode_shift_click_extends_selection() {
    let (_dir, mut app) = ready_edit_app("hello world\n");
    let gutter = app.content_gutter_width() as u16;
    let x = app.ui_regions.content_inner.x + gutter + 2;
    let y = app.ui_regions.content_inner.y + 1;
    // 先点击定位 caret 到开头
    app.handle_mouse(mouse_down(app.ui_regions.content_inner.x + gutter, y));
    // Shift+click 扩展选区
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::SHIFT,
    });
    // 应有选区
    let sel = app.edit_selection_range(0);
    assert!(sel.is_some(), "shift+click should create selection");
}

#[test]
fn edit_mode_shift_up_selects_backward_range() {
    // 反向选区（head 在 anchor 之前）曾因 anchor_after 跟随 head 而塌缩成点
    let (_dir, mut app) = ready_edit_app("aaa\nbbb\nccc\n");
    // caret 移到第 3 行
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.edit_caret_position(), Some((2, 0)));
    // Shift+Up 反向选中第 2 行
    app.handle_key(modified_key(KeyCode::Up, KeyModifiers::SHIFT));
    assert_eq!(
        app.edit_selection_range(1),
        Some(0..3),
        "backward selection should cover line 1 fully"
    );
    assert_eq!(app.edit_selection_range(0), None);
    // end 行 byte=0：app 版 range 返回空区间（与预览选区一致，渲染/删除均无害）
    assert_eq!(app.edit_selection_range(2), Some(0..0));
    // 输入替换选区内容
    app.handle_key(key(KeyCode::Char('X')));
    assert_eq!(
        app.tab().content.lines,
        vec!["aaa", "Xccc", ""],
        "typing should replace the backward selection"
    );
}

#[test]
fn edit_mode_shift_left_selects_backward_on_line() {
    let (_dir, mut app) = ready_edit_app("hello world\n");
    // caret 移到行尾，Shift+Left 反向选中 " world"
    app.handle_key(key(KeyCode::End));
    for _ in 0..6 {
        app.handle_key(modified_key(KeyCode::Left, KeyModifiers::SHIFT));
    }
    assert_eq!(
        app.edit_selection_range(0),
        Some(5..11),
        "backward selection should cover bytes 5..11"
    );
    // 输入替换
    app.handle_key(key(KeyCode::Char('X')));
    assert_eq!(app.tab().content.lines, vec!["helloX", ""]);
}

#[test]
fn edit_mode_backspace_deletes_backward_selection() {
    let (_dir, mut app) = ready_edit_app("hello world\n");
    app.handle_key(key(KeyCode::End));
    for _ in 0..6 {
        app.handle_key(modified_key(KeyCode::Left, KeyModifiers::SHIFT));
    }
    assert_eq!(app.edit_selection_range(0), Some(5..11));
    // Backspace 删除反向选区
    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(
        app.tab().content.lines,
        vec!["hello", ""],
        "backspace should delete the backward selection"
    );
    assert_eq!(app.edit_caret_position(), Some((0, 5)));
}

#[test]
fn edit_mode_reverse_drag_selects_range() {
    let (_dir, mut app) = ready_edit_app("aaa\nbbb\nccc\n");
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let gutter = app.content_gutter_width() as u16;
    let x0 = app.ui_regions.content_inner.x + gutter;
    let y = app.ui_regions.content_inner.y;

    // 从第 3 行向上拖拽到第 1 行（反向）
    app.handle_mouse(mouse_down(x0 + 1, y + 2));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), x0 + 1, y));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x0 + 1, y));

    // anchor=(2,1), head=(0,1)，归一化应为 ((0,1),(2,1))
    assert_eq!(app.edit_selection_range(0), Some(1..3), "line 0 tail");
    assert_eq!(app.edit_selection_range(1), Some(0..3), "line 1 full");
    assert_eq!(app.edit_selection_range(2), Some(0..1), "line 2 head");
}

#[test]
fn edit_mode_shift_click_reverse_extends_selection() {
    let (_dir, mut app) = ready_edit_app("aaa\nbbb\nccc\n");
    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let gutter = app.content_gutter_width() as u16;
    let x0 = app.ui_regions.content_inner.x + gutter;
    let y = app.ui_regions.content_inner.y;

    // 先点击第 3 行定位 caret
    app.handle_mouse(mouse_down(x0, y + 2));
    assert_eq!(app.edit_caret_position(), Some((2, 0)));
    // Shift+click 第 1 行（反向）
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x0,
        row: y,
        modifiers: KeyModifiers::SHIFT,
    });
    // anchor=(2,0), head=(0,0)，归一化应为 ((0,0),(2,0))
    assert_eq!(app.edit_selection_range(0), Some(0..3));
    assert_eq!(app.edit_selection_range(1), Some(0..3));
    // end 行 byte=0：空区间（与预览选区行为一致）
    assert_eq!(app.edit_selection_range(2), Some(0..0));
}

#[test]
fn edit_mode_save_stays_active_and_esc_exits() {
    let (dir, mut app) = ready_edit_app("hello\n");
    let file_path = dir.path().join("edit.txt");

    // 编辑并保存
    app.handle_key(key(KeyCode::End));
    app.handle_key(key(KeyCode::Char('!')));
    app.handle_key(modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL));

    // 保存后仍在编辑模式
    assert!(app.edit_is_active());
    assert!(!app.edit_is_dirty());
    assert_eq!(fs::read_to_string(&file_path).unwrap(), "hello!\n");

    // Esc 退出（已保存，直接退出）
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.edit_is_active());
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn modified_key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn mouse_down(column: u16, row: u16) -> MouseEvent {
    mouse(MouseEventKind::Down(MouseButton::Left), column, row)
}

fn mouse_right_down(column: u16, row: u16) -> MouseEvent {
    mouse(MouseEventKind::Down(MouseButton::Right), column, row)
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn visible_paths(app: &App) -> Vec<PathBuf> {
    app.visible_entries()
        .iter()
        .map(|entry| entry.relative.clone())
        .collect()
}

fn settle(app: &mut App) {
    app.wait_for_background();
}

fn ready_app(path: PathBuf) -> anyhow::Result<App> {
    let mut app = App::with_system_open_disabled(path)?;
    // Pin the tree to the left, visible, and focused so layout and key
    // routing assertions stay deterministic; the right-side default and
    // collapse are covered by unit tests.
    app.set_tree_side(TreeSide::Left);
    app.set_tree_hidden(false);
    app.focused_pane = FocusPane::Tree;
    settle(&mut app);
    Ok(app)
}

fn ready_app_with_preview_registry(
    path: PathBuf,
    registry: PreviewRegistry,
) -> anyhow::Result<App> {
    let mut app = App::with_preview_registry_and_system_open_disabled(path, registry)?;
    app.set_tree_side(TreeSide::Left);
    app.set_tree_hidden(false);
    app.focused_pane = FocusPane::Tree;
    settle(&mut app);
    Ok(app)
}

fn submodule_projection_fixture(state: SubmoduleProjectionState) -> (TestRepo, App) {
    let source = TestRepo::new();
    source.write("tracked.txt", "source initial\n");
    source.commit_all("source initial");

    let parent = TestRepo::new();
    let output = Command::new("git")
        .args([
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
        ])
        .arg(source.root())
        .arg("child")
        .current_dir(parent.root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "submodule add failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    parent.commit_all("add child");

    let child = parent.root().join("child");
    git(&child, &["config", "user.name", "Latte Lens Tests"]);
    git(
        &child,
        &["config", "user.email", "latte-lens@example.invalid"],
    );
    match state {
        SubmoduleProjectionState::InternalOnly => {
            write_file(&child, "tracked.txt", "internal only\n");
        }
        SubmoduleProjectionState::PointerOnly => {
            write_file(&child, "tracked.txt", "advanced pointer\n");
            git(&child, &["add", "--all"]);
            git(&child, &["commit", "--quiet", "-m", "advance pointer"]);
        }
        SubmoduleProjectionState::PointerAndInternal => {
            write_file(&child, "tracked.txt", "advanced pointer\n");
            git(&child, &["add", "--all"]);
            git(&child, &["commit", "--quiet", "-m", "advance pointer"]);
            write_file(&child, "tracked.txt", "pointer and internal\n");
        }
    }

    let mut app = ready_app(parent.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);
    (parent, app)
}

#[cfg(unix)]
fn make_fifo(path: &Path) {
    let output = Command::new("mkfifo").arg(path).output().unwrap();
    assert!(
        output.status.success(),
        "mkfifo failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
fn completes_within(description: &'static str, operation: impl FnOnce() + Send + 'static) {
    use std::{
        panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
        sync::mpsc::{self, RecvTimeoutError},
        thread,
        time::Duration,
    };

    let (sender, receiver) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || {
        let outcome = catch_unwind(AssertUnwindSafe(operation));
        let _ = sender.send(outcome);
    });
    match receiver.recv_timeout(Duration::from_secs(3)) {
        Ok(outcome) => {
            handle.join().expect("timeout fixture wrapper panicked");
            if let Err(payload) = outcome {
                resume_unwind(payload);
            }
        }
        Err(RecvTimeoutError::Disconnected) => {
            handle.join().expect("timeout fixture panicked");
            panic!("{description} disconnected without reporting a result");
        }
        Err(RecvTimeoutError::Timeout) => {
            panic!("{description} exceeded the 3 second safety bound");
        }
    }
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["-c", "init.defaultBranch=main", "init", "--quiet"]);
    git(root, &["config", "user.name", "Latte Lens Tests"]);
    git(
        root,
        &["config", "user.email", "latte-lens@example.invalid"],
    );
}

fn write_file(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_with_path(root: &Path, before: &[&str], path: &Path, after: &[&str]) {
    let output = Command::new("git")
        .args(before)
        .arg(path)
        .args(after)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn tree_show_button_renders_when_hidden() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("file.txt"), "hello\n").unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    app.set_tree_side(TreeSide::Right);

    let backend = TestBackend::new(120, 30);
    let mut terminal = Terminal::new(backend).unwrap();

    // Draw with tree visible: both buttons share the same position.
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let visible_pos = app.ui_regions.tree_hide_button;
    assert!(visible_pos.width > 0);

    // Hide tree and draw again: show button must be at the same position
    // and must actually render the arrow glyph (not be overwritten by the
    // content header).
    app.set_tree_hidden(true);
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let show = app.ui_regions.tree_show_button;
    assert_eq!(
        show, visible_pos,
        "hide/show buttons must share one position"
    );

    let buffer = terminal.backend().buffer();
    let mut found = false;
    for x in show.x..show.x.saturating_add(show.width) {
        for y in show.y..show.y.saturating_add(show.height) {
            let symbol = buffer[(x, y)].symbol();
            if symbol.contains('«') || symbol.contains('»') {
                found = true;
            }
        }
    }
    assert!(found, "show button arrow should be rendered at {show:?}");
}

#[test]
fn clicking_hide_button_does_not_trigger_search() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("file.txt"), "hello\n").unwrap();
    let mut app = ready_app(directory.path().to_path_buf()).unwrap();
    app.set_tree_side(TreeSide::Right);

    let backend = TestBackend::new(120, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();

    // Click the hide button
    let btn = app.ui_regions.tree_hide_button;
    assert!(btn.width > 0, "hide button should be positioned");
    let click_x = btn.x + 1; // click inside the button
    let click_y = btn.y;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        click_x,
        click_y,
    ));

    // Tree should be hidden, search should NOT be open
    assert!(
        !app.search_is_active(),
        "search should not open when clicking hide button"
    );
    // After hiding, the show button must be positioned (proves toggle ran).
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    assert!(
        app.ui_regions.tree_show_button.width > 0,
        "tree should be hidden after clicking hide button"
    );
}

// ---------------------------------------------------------------------------
// Markdown preview: source by default, `m` switches to the rendered view
// ---------------------------------------------------------------------------

const MD_DOC: &str = "# Heading One\n\n- alpha\n- beta\n\n> a quote line\n";

fn md_fixture(files: &[(&str, &str)]) -> PathBuf {
    let directory = tempfile::tempdir().unwrap();
    for (name, body) in files {
        fs::write(directory.path().join(name), body).unwrap();
    }
    directory.keep()
}

#[test]
fn markdown_opens_in_source_view_by_default_with_line_numbers() {
    let root = md_fixture(&[("a.md", MD_DOC), ("z.txt", "x\n")]);
    let app = ready_app(root).unwrap();
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);
    let joined = app.tab().content.lines.join("\n");
    assert!(joined.contains("# Heading One"));
    assert!(joined.contains("- alpha"));
    assert!(joined.contains("> a quote line"));
}

#[test]
fn m_toggles_between_source_and_rendered_roundtrip() {
    let root = md_fixture(&[("a.md", MD_DOC)]);
    let mut app = ready_app(root).unwrap();
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));

    // Source -> rendered.
    app.handle_key(key(KeyCode::Char('m')));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("markdown"));
    assert!(!app.tab().content.show_line_numbers);
    assert!(app.tab().content.lines.join("\n").contains('•'));

    // Rendered -> source.
    app.handle_key(key(KeyCode::Char('m')));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);
}

#[test]
fn m_is_a_noop_for_plain_text_files() {
    let root = md_fixture(&[("a.md", MD_DOC), ("z.txt", "plain body\n")]);
    let mut app = ready_app(root).unwrap();
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));

    // Switch the Markdown file to its rendered view.
    app.handle_key(key(KeyCode::Char('m')));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("markdown"));

    // Move down to the text file.
    app.handle_key(key(KeyCode::Down));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));

    app.handle_key(key(KeyCode::Char('m')));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);
}

#[test]
fn switching_to_a_different_markdown_file_reopens_source() {
    let root = md_fixture(&[("a.md", "# A\n\n- a\n"), ("b.md", "# B\n\n- b\n")]);
    let mut app = ready_app(root).unwrap();
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));

    // Switch the first file to its rendered view.
    app.handle_key(key(KeyCode::Char('m')));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("markdown"));

    // Select the next markdown file; it must follow the source default again.
    app.handle_key(key(KeyCode::Down));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);
    assert!(app.tab().content.lines.join("\n").contains("- b"));
}

#[test]
fn reloading_preview_keeps_source_presentation() {
    let root = md_fixture(&[("a.md", MD_DOC)]);
    let mut app = ready_app(root).unwrap();
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));

    // p reloads the preview of the same document; the source default persists.
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);
}

#[test]
fn rendered_toggle_survives_preview_reload_and_diff_roundtrip() {
    // The rendered choice is a per-document session preference: p reloads and
    // d -> p round-trips must keep the rendered view, while opening another
    // Markdown file resets to source (covered separately).
    let fixture = TestRepo::new();
    fixture.write("a.md", "# Heading\n\n- alpha\n");
    fixture.commit_all("initial");
    fixture.write("a.md", "# Heading\n\n- alpha changed\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));

    app.handle_key(key(KeyCode::Char('m')));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("markdown"));
    assert!(!app.tab().content.show_line_numbers);

    // A plain Preview reload keeps the rendered view.
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("markdown"));
    assert!(!app.tab().content.show_line_numbers);

    // d -> p also keeps it even though the Diff snapshot has no identity.
    app.handle_key(key(KeyCode::Char('d')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("markdown"));
    assert!(
        !app.tab().content.show_line_numbers,
        "d -> p must retain the rendered presentation for the same file"
    );
}

#[test]
fn find_searches_rendered_text_not_raw_markup() {
    let root = md_fixture(&[("a.md", MD_DOC)]);
    let mut app = ready_app(root).unwrap();

    // Switch to the rendered view; find runs against rendered text.
    app.handle_key(key(KeyCode::Char('m')));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("markdown"));

    // A rendered-only token matches.
    app.handle_key(modified_key(KeyCode::Char('f'), KeyModifiers::CONTROL));
    for character in "alpha".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    assert_eq!(app.preview_find_position().map(|(_, count)| count), Some(1));
    app.handle_key(key(KeyCode::Esc));

    // The raw heading marker never appears in rendered output.
    app.handle_key(modified_key(KeyCode::Char('f'), KeyModifiers::CONTROL));
    app.handle_key(key(KeyCode::Char('#')));
    assert_eq!(app.preview_find_position().map(|(_, count)| count), Some(0));
}

#[test]
fn edit_mode_is_blocked_in_rendered_view_but_works_after_source_toggle() {
    let root = md_fixture(&[("a.md", MD_DOC)]);
    let mut app = ready_app(root).unwrap();

    // Source is the default; switch to rendered, where edit stays blocked.
    app.handle_key(key(KeyCode::Char('m')));
    settle(&mut app);
    assert_eq!(app.tab().content.provider.as_deref(), Some("markdown"));
    app.handle_key(key(KeyCode::Char('l')));

    app.handle_key(key(KeyCode::Char('i')));
    assert!(!app.edit_is_active());

    app.handle_key(key(KeyCode::Char('m')));
    settle(&mut app);
    app.handle_key(key(KeyCode::Char('i')));
    assert!(
        app.edit_is_active(),
        "edit mode must be available in the source view"
    );
}

#[test]
fn diff_then_preview_keeps_source_presentation() {
    // Real uncommitted change so `d` loads a genuine diff snapshot (which has
    // no content identity); returning to Preview with `p` must keep the source
    // presentation (now the default for Markdown).
    let fixture = TestRepo::new();
    fixture.write("a.md", "# Heading\n\n- alpha\n");
    fixture.commit_all("initial");
    fixture.write("a.md", "# Heading\n\n- alpha changed\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);

    // Inspect the diff: a patch is shown without a preview identity.
    app.handle_key(key(KeyCode::Char('d')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
    assert!(
        app.tab().content.lines.join("\n").contains("alpha changed"),
        "the diff view must show the modified patch hunk"
    );

    // Back to Preview: the independent anchor keeps the source view.
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(
        app.tab().content.show_line_numbers,
        "d -> p must retain the source presentation for the same file"
    );
}

#[test]
fn escaping_text_search_restores_source_view_and_first_m_opens_rendered() {
    let fixture = TestRepo::new();
    fixture.write("a.md", "# Heading\n\nzzmarkertoken body\n");
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));

    // A content hit carries source coordinates and previews Markdown in source.
    app.handle_key(modified_key(KeyCode::Char('t'), KeyModifiers::CONTROL));
    assert_eq!(app.search_mode(), Some(SearchMode::Text));
    for character in "zzmarkertoken".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    settle(&mut app);
    assert_eq!(app.search_results().len(), 1);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);

    // Cancel: the pre-search content and preference are restored together, so
    // the footer hint and the actual view agree.
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.search_is_active());
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);

    // One `m` must now move source -> rendered exactly once.
    app.handle_key(key(KeyCode::Char('m')));
    settle(&mut app);
    assert_eq!(
        app.tab().content.provider.as_deref(),
        Some("markdown"),
        "the first m after restoring a source view must open rendered preview"
    );
    assert!(!app.tab().content.show_line_numbers);
}

#[test]
fn file_name_search_follows_source_default_for_markdown() {
    let fixture = TestRepo::new();
    fixture.write("uniqdoc.md", "# Heading\n\n- zzmarkertoken line\n");

    // File-name search (`/`) has no source coordinates: it follows the normal
    // open policy, so a new Markdown document opens in source like everywhere
    // else.
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.handle_key(key(KeyCode::Char('/')));
    assert_eq!(app.search_mode(), Some(SearchMode::Files));
    for character in "uniqdoc".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    settle(&mut app);
    assert_eq!(app.search_results().len(), 1);
    assert_eq!(app.search_results()[0].line_number, None);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);
    app.handle_key(key(KeyCode::Enter));
    settle(&mut app);
    assert!(!app.search_is_active());
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);

    // Content text search (Ctrl+T) also lands in the source view so the match
    // highlight lands on the correct line.
    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.handle_key(modified_key(KeyCode::Char('t'), KeyModifiers::CONTROL));
    for character in "zzmarkertoken".chars() {
        app.handle_key(key(KeyCode::Char(character)));
    }
    settle(&mut app);
    assert_eq!(app.search_results().len(), 1);
    assert!(app.search_results()[0].line_number.is_some());
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);
}

#[test]
fn nested_repository_git_change_keeps_markdown_source_across_p_and_d() {
    // A Markdown change inside a nested repository: the RepoChange target uses
    // a path relative to the nested repo, while the loaded identity is
    // workspace-relative. The source pin must survive Preview reloads and
    // d -> p despite the differing path bases.
    let fixture = TestRepo::new();
    fixture.write("root.txt", "root body\n");
    fixture.commit_all("root initial");

    let nested = fixture.root().join("vendor/nested");
    init_repo(&nested);
    write_file(&nested, "docs/guide.md", "# Guide\n\nold body\n");
    git(&nested, &["add", "--all"]);
    git(&nested, &["commit", "--quiet", "-m", "nested initial"]);
    write_file(&nested, "docs/guide.md", "# Guide\n\nnested md marker\n");

    let mut app = ready_app(fixture.root().to_path_buf()).unwrap();
    app.set_tree_scope(TreeScope::GitChanges);
    settle(&mut app);

    // Make sure the nested change is the active selection.
    for _ in 0..5 {
        if app
            .tab()
            .content
            .lines
            .iter()
            .any(|line| line.contains("nested md marker"))
        {
            break;
        }
        app.handle_key(key(KeyCode::Char('n')));
        settle(&mut app);
    }
    assert!(
        app.tab()
            .content
            .lines
            .iter()
            .any(|line| line.contains("nested md marker")),
        "the nested repository change must be selected"
    );

    // Preview opens the Markdown file in its default source view.
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(app.tab().content.provider.as_deref(), Some("text"));
    assert!(app.tab().content.show_line_numbers);

    // A plain Preview reload of the nested change keeps source.
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert_eq!(
        app.tab().content.provider.as_deref(),
        Some("text"),
        "reloading a nested-repo Markdown change must retain source"
    );
    assert!(app.tab().content.show_line_numbers);

    // d -> p must also retain the source choice.
    app.handle_key(key(KeyCode::Char('d')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Diff);
    app.handle_key(key(KeyCode::Char('p')));
    settle(&mut app);
    assert_eq!(app.tab().content.mode, ContentMode::Preview);
    assert_eq!(
        app.tab().content.provider.as_deref(),
        Some("text"),
        "d -> p on a nested-repo Markdown change must retain source"
    );
    assert!(app.tab().content.show_line_numbers);
}
