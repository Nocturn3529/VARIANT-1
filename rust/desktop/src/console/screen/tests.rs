use super::*;

fn grid(cols: u16, rows: u16) -> Screen {
    Screen::new(Dimensions { cols, rows })
}

fn text(screen: &Screen, row: usize) -> String {
    screen
        .selection((row, 0), (row, screen.columns() - 1))
        .trim_end()
        .to_owned()
}

#[test]
fn overwrite_position_erase_and_restore_cover_progress_redraws() {
    let mut screen = grid(12, 4);
    screen.feed("print 10%\rprint 99%\x1b[K\x1b7\x1b[3;2Habc\x1b[2D\x1b[P\x1b8!");
    assert_eq!(text(&screen, 0), "print 99%!");
    assert_eq!(text(&screen, 2), " ac");
    assert_eq!(screen.cursor(), Some((10, 0)));
    screen.feed("\x1b[3;2H\x1b[@Z\x1b[2C\x1b[1K");
    assert_eq!(text(&screen, 2), "");
    screen.feed("\x1b[2J\x1b[H\x1b[4mA\x1b[24mB");
    assert_eq!(text(&screen, 0), "AB");
    assert!(screen.line(0).unwrap().cells[0].style.underline);
    assert!(!screen.line(0).unwrap().cells[1].style.underline);
}

#[test]
fn vt_grid_switch_restores_primary_scroll_and_cursor_and_tracks_modes() {
    let mut s = grid(8, 3);
    s.feed("0\r\n1\r\n2\r\n3");
    assert_eq!(s.rows(), 4);
    s.feed("\x1b[?1049h\x1b[?25l\x1b[?2004h\x1b[?1h\x1b[Hhead\r\nmid\r\nfoot");
    assert!(s.alternate_screen() && s.application && s.bracketed && s.cursor().is_none());
    s.feed("\x1b[2;3r\x1b[3;1H\nlast");
    assert_eq!(s.selection((0, 0), (2, 7)), "head\nfoot\nlast");
    s.feed("\x1b[?1;25;2004l\x1b[?1049l\x1b[?25h");
    assert!(!s.alternate_screen() && !s.application && !s.bracketed);
    assert_eq!(s.cursor(), Some((1, 3)));
    assert_eq!(s.selection((0, 0), (3, 7)), "0\n1\n2\n3");
    s.feed("\x1b[3J");
    assert_eq!(s.rows(), 3);
    assert_eq!(text(&s, 0), "1");
}

#[test]
fn wide_glyphs_zero_width_marks_wrap_and_erase_as_complete_cells() {
    let mut s = grid(6, 3);
    s.feed("e\u{301}東京!7");
    assert_eq!(s.cursor(), Some((1, 1)));
    assert_eq!(s.selection((0, 0), (1, 0)), "e\u{301}東京!7");
    assert_eq!(s.selection((0, 2), (0, 2)), "東");
    s.feed("\x1b[1;3H\x1b[X");
    assert_eq!(text(&s, 0), "e\u{301}  京!");
    s.feed("\x1b[2;1H\x1b(0lqk\x1b(B");
    assert_eq!(text(&s, 1), "┌─┐");
}

#[test]
fn ansi_colors_survive_fragmented_input_but_osc_dcs_queries_and_bidi_never_become_text() {
    let mut s = grid(14, 2);
    let source = "\x1b[1;91;48;5;120mA\x1b[0;38:2::12:25:210mB\x1b[0;8mHIDE\x1b[0m!\x1b]52;c;bad\x07\x1bPprivate\x1b\\\u{202e}\x1b[6n";
    for c in source.chars() {
        s.feed(&c.to_string());
    }
    assert_eq!(text(&s, 0), "AB    !");
    let row = &s.line(0).unwrap().cells;
    assert_eq!(row[0].style.fg, Color::Index(9));
    assert_eq!(row[0].style.bg, Color::Index(120));
    assert!(row[0].style.bold);
    assert_eq!(row[1].style.fg, Color::Rgb(12, 25, 210));
    assert_eq!(row[6].style, Style::default());
}

#[test]
fn scrollback_and_untrusted_parameters_are_bounded_across_resize() {
    let mut s = grid(4, 3);
    for _ in 0..3000 {
        s.feed("abc\r\n");
    }
    assert!(s.rows() <= 2051 && s.discarded > 0);
    s.feed("\x1b[?1049h\x1b[3;4H\x1b7X");
    s.resize(Dimensions { cols: 2, rows: 1 });
    s.feed("\x1b8\x1b[999999999999999H\x1b[65535;65535H\x1b[65535P\x1b[65535A\x1b[65535S\x1b[?1049l\x1b[3J\rX");
    assert!(s.cursor().is_some_and(|(x, y)| x <= 1 && y == 0));
    assert!(text(&s, 0).starts_with('X'));
    s.feed(&format!("\x1b[{}mZ", "9;".repeat(2000)));
    assert_eq!(text(&s, 0), "XZ");
}
