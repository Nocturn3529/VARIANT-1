use super::*;

struct ShortReads<'a>(&'a [u8], usize);

impl Read for ShortReads<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let limit = out.len().min(self.1);
        self.0.read(&mut out[..limit])
    }
}

#[test]
fn every_split_preserves_decoding_and_line_endings() {
    let input = b"\0\r\n\xe2\x82\xac\r\r\n\xf0\x9f\x90\x9a\n\xff\xc0\x80\xe2\x82";
    let text = "\0\r\n€\r\r\n🐚\n����";
    for width in 1..=input.len() {
        for complete in [false, true] {
            let s = read_snapshot(
                ShortReads(input, width),
                1,
                2_000,
                8_000,
                text.len(),
                complete,
            )
            .unwrap();
            assert_eq!(s.total_lines, 5);
            assert_eq!(s.selected_lines, 5);
            assert_eq!(s.selected, text.as_bytes());
            assert_eq!(s.full.as_deref(), complete.then_some(text.as_bytes()));
            assert_eq!(s.source, <[u8; 32]>::from(Sha256::digest(input)));
            assert_eq!(s.decoded, <[u8; 32]>::from(Sha256::digest(text)));
        }
    }
}

#[test]
fn oversized_later_line_rolls_back_only_its_own_prefix() {
    for width in 1..10 {
        let s = read_snapshot(
            ShortReads(b"skip\rA\r\nlonger\nB", width),
            2,
            2_000,
            7,
            0,
            false,
        )
        .unwrap();
        assert_eq!((s.total_lines, s.selected_lines), (4, 1));
        assert!(s.byte_limited && !s.oversized_first);
        assert_eq!(s.selected, b"A\r\n");
        assert!(s.full.is_none());
    }
}

#[test]
fn oversized_first_line_stops_on_a_codepoint() {
    let input = "abc🐚\r\nB\r".as_bytes();
    for width in 1..10 {
        for complete in [false, true] {
            let s = read_snapshot(ShortReads(input, width), 1, 2_000, 5, input.len(), complete)
                .unwrap();
            assert_eq!((s.total_lines, s.selected_lines), (2, 1));
            assert!(s.byte_limited && s.oversized_first);
            assert_eq!(s.selected, b"abc");
            assert_eq!(s.full.as_deref(), complete.then_some(input));
        }
    }
}

#[test]
fn complete_artifact_includes_lines_outside_the_display_window() {
    let bytes = b"one\r\ntwo\nlast";
    let s = read_snapshot(bytes.as_slice(), 1, 1, 5, bytes.len(), true).unwrap();
    assert_eq!(s.selected, b"one\r\n");
    assert_eq!(s.full.as_deref(), Some(bytes.as_slice()));
    assert_eq!((s.total_lines, s.selected_lines), (3, 1));
    assert!(!s.byte_limited && !s.oversized_first);
}

#[test]
fn never_publish_a_prefix_on_decode_expansion_or_read_failure() {
    assert_eq!(
        read_snapshot(&b"ok\xff\xff"[..], 1, 2_000, 8_000, 5, true)
            .unwrap_err()
            .kind(),
        io::ErrorKind::FileTooLarge
    );
    struct Failure;
    impl Read for Failure {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }
    assert_eq!(
        read_snapshot((&b"ok"[..]).chain(Failure), 1, 2_000, 8_000, 5, true)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Other
    );
}

#[test]
fn reject_invalid_windows_before_reading() {
    struct Unread;
    impl Read for Unread {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("invalid request read from the file")
        }
    }
    for (offset, limit, complete) in [(0, 1, false), (1, 0, false), (2, 1, true)] {
        assert_eq!(
            read_snapshot(Unread, offset, limit, 8_000, 1_000_000, complete)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
