use super::*;

struct ShortReads<'a>(&'a [u8], usize);

impl Read for ShortReads<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let limit = out.len().min(self.1);
        self.0.read(&mut out[..limit])
    }
}

fn request() -> Request {
    Request {
        handle: -1,
        offset: 1,
        limit: 2_000,
        display_limit: 8_000,
        output: std::ptr::null_mut(),
        capacity: 0,
        complete: 0,
    }
}

#[test]
fn every_split_preserves_decoding_and_line_endings() {
    let input = b"\0\r\n\xe2\x82\xac\r\r\n\xf0\x9f\x90\x9a\n\xff\xc0\x80\xe2\x82";
    let text = "\0\r\n€\r\r\n🐚\n����";
    for width in 1..=input.len() {
        for complete in [0, 1] {
            let mut out = [0; 128];
            let req = Request {
                complete,
                ..request()
            };
            let s = scan(ShortReads(input, width), &req, &mut out).unwrap();
            assert_eq!(s.lines, 5);
            assert_eq!(s.selected_lines, 5);
            assert_eq!(s.selected_bytes, text.len());
            assert_eq!(&out[..s.written], text.as_bytes());
            assert_eq!(s.source, <[u8; 32]>::from(Sha256::digest(input)));
            assert_eq!(s.decoded, <[u8; 32]>::from(Sha256::digest(text)));
        }
    }
}

#[test]
fn oversized_later_line_rolls_back_only_its_own_prefix() {
    for width in 1..10 {
        let req = Request {
            offset: 2,
            display_limit: 7,
            ..request()
        };
        let mut out = [0; 7];
        let s = scan(ShortReads(b"skip\rA\r\nlonger\nB", width), &req, &mut out).unwrap();
        assert_eq!((s.lines, s.selected_lines), (4, 1));
        assert_eq!((s.byte_limited, s.oversized_first), (1, 0));
        assert_eq!(&out[..s.written], b"A\r\n");
    }
}

#[test]
fn oversized_first_line_stops_on_a_codepoint() {
    for width in 1..10 {
        let req = Request {
            display_limit: 5,
            ..request()
        };
        let mut out = [0; 5];
        let s = scan(ShortReads("abc🐚\r\nB\r".as_bytes(), width), &req, &mut out).unwrap();
        assert_eq!((s.lines, s.selected_lines), (2, 1));
        assert_eq!((s.byte_limited, s.oversized_first), (1, 1));
        assert_eq!(&out[..s.written], b"abc");
    }
}

#[test]
fn never_publish_a_prefix_on_decode_expansion_or_read_failure() {
    let mut out = [0; 5];
    let req = Request {
        complete: 1,
        ..request()
    };
    assert_eq!(
        scan(&b"ok\xff\xff"[..], &req, &mut out).err(),
        Some(EXCEEDED)
    );
    struct Failure;
    impl Read for Failure {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }
    assert_eq!(
        scan((&b"ok"[..]).chain(Failure), &req, &mut out).err(),
        Some(IO_ERROR)
    );
}

#[test]
fn reject_invalid_abi_calls_before_reading() {
    let req = request();
    let mut out = Summary::default();
    assert_eq!(
        unsafe { variant1_read_file(std::ptr::null(), &mut out) },
        INVALID
    );
    assert_eq!(unsafe { variant1_read_file(&req, &mut out) }, INVALID);
    assert_eq!(
        unsafe { variant1_read_file(&req, std::ptr::null_mut()) },
        INVALID
    );
}
