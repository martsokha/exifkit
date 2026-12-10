use alloc::vec::Vec;

use super::*;

#[test]
fn slice_reads_are_bounds_checked() {
    let mut input = Slice(&[1, 2, 3]);
    let mut two = [0u8; 2];
    assert!(input.read_at(1, &mut two).unwrap());
    assert_eq!(two, [2, 3]);
    assert!(!input.read_at(2, &mut two).unwrap());
    assert!(!input.read_at(u64::MAX, &mut [0u8; 1]).unwrap());
    assert_eq!(input.len().unwrap(), Some(3));
}

#[test]
#[cfg(feature = "std")]
fn bytes_agree_on_slices_and_streams() {
    let data = [1u8, 2, 3];
    let mut stream = Stream::new(std::io::Cursor::new(&data[..]));
    let inverted = core::ops::Range { start: 3, end: 1 };
    for range in [1..3, 2..2, 9..9, inverted] {
        let from_slice = Slice(&data).bytes(range.clone()).unwrap().into_owned();
        let from_stream = stream.bytes(range).unwrap().into_owned();
        assert_eq!(from_slice, from_stream);
    }
    // Past the end, both fail.
    assert!(Slice(&data).bytes(2..5).is_err());
    assert!(stream.bytes(2..5).is_err());
}

/// A stream that counts its seeks, and fails the read it is told to.
#[cfg(feature = "std")]
struct Watched {
    inner: std::io::Cursor<Vec<u8>>,
    seeks: usize,
    reads: usize,
    fail_read: Option<usize>,
}

#[cfg(feature = "std")]
impl Watched {
    fn new(data: &[u8]) -> Stream<Self> {
        Stream::new(Self {
            inner: std::io::Cursor::new(data.to_vec()),
            seeks: 0,
            reads: 0,
            fail_read: None,
        })
    }
}

#[cfg(feature = "std")]
impl std::io::Read for Watched {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reads += 1;
        if self.fail_read == Some(self.reads) {
            // Move the stream, as a failed read may.
            self.inner.set_position(3);
            return Err(std::io::Error::other("failed read"));
        }
        self.inner.read(buf)
    }
}

#[cfg(feature = "std")]
impl std::io::Seek for Watched {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.seeks += 1;
        self.inner.seek(to)
    }
}

#[test]
#[cfg(feature = "std")]
fn stream_reads_agree_with_slice_reads() {
    let data: Vec<u8> = (0..100_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let mut stream = Watched::new(&data);
    let mut slice = Slice(&data);
    // A fixed xorshift sequence of offsets and lengths, around the end
    // and the window's size too.
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % below
    };
    for _ in 0..5_000 {
        let offset = next(110_000);
        let len = 1 + match next(3) {
            0 => next(16),
            1 => next(4096),
            _ => next(3 * WINDOW as u64),
        } as usize;
        let (mut a, mut b) = (alloc::vec![0; len], alloc::vec![0; len]);
        let read = slice.read_at(offset, &mut a).unwrap();
        assert_eq!(
            stream.read_at(offset, &mut b).unwrap(),
            read,
            "{offset}+{len}"
        );
        if read {
            assert_eq!(a, b, "{offset}+{len}");
        }
    }
}

#[test]
#[cfg(feature = "std")]
fn sequential_stream_reads_do_not_seek() {
    let data: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
    let mut stream = Watched::new(&data);
    let mut at = 0u64;
    // Small reads, reads across the window's end, and reads larger than
    // the window, each starting where the last one ended.
    for len in [2, 2, 100, WINDOW - 50, 100, WINDOW, 4, 3 * WINDOW, 2, 1] {
        let mut buf = alloc::vec![0; len];
        assert!(stream.read_at(at, &mut buf).unwrap());
        assert_eq!(buf, data[at as usize..at as usize + len]);
        at += len as u64;
    }
    // The first read seeks, as the stream may be anywhere.
    assert_eq!(stream.inner.seeks, 1);
    // Reading back within the window does not seek either.
    let mut buf = [0u8; 4];
    assert!(stream.read_at(at - 3, &mut buf[..3]).unwrap());
    assert_eq!(stream.inner.seeks, 1);
    // Measuring the stream seeks once, however often it is asked.
    assert_eq!(stream.len().unwrap(), Some(200_000));
    assert_eq!(stream.len().unwrap(), Some(200_000));
    assert_eq!(stream.inner.seeks, 2);
    // Then a read elsewhere seeks back, and reads what is there.
    assert!(stream.read_at(0, &mut buf).unwrap());
    assert_eq!(buf, data[..4]);
    assert_eq!(stream.inner.seeks, 3);
}

#[test]
#[cfg(feature = "std")]
fn stream_reads_past_the_end_fail_cleanly() {
    let data: Vec<u8> = (0..10u8).collect();
    let mut stream = Watched::new(&data);
    let mut four = [0u8; 4];
    assert!(!stream.read_at(8, &mut four).unwrap());
    assert!(!stream.read_at(10, &mut four[..1]).unwrap());
    assert!(!stream.read_at(u64::from(u32::MAX), &mut four).unwrap());
    assert!(!stream.read_at(0, &mut alloc::vec![0; WINDOW + 1]).unwrap());
    assert!(stream.read_at(6, &mut four).unwrap());
    assert_eq!(four, [6, 7, 8, 9]);
    // Partly in the window and partly past the end.
    assert!(!stream.read_at(9, &mut [0u8; 2]).unwrap());
    assert_eq!(stream.len().unwrap(), Some(10));
    assert!(stream.read_at(0, &mut four).unwrap());
    assert_eq!(four, [0, 1, 2, 3]);
}

#[test]
#[cfg(feature = "std")]
fn a_failed_stream_read_does_not_trust_the_position() {
    let data: Vec<u8> = (0..100u8).collect();
    let mut stream = Watched::new(&data);
    stream.inner.fail_read = Some(1);
    let mut four = [0u8; 4];
    assert!(stream.read_at(20, &mut four).is_err());
    // The failed read moved the stream: the next read seeks back.
    assert!(stream.read_at(24, &mut four).unwrap());
    assert_eq!(four, [24, 25, 26, 27]);
    assert_eq!(stream.inner.seeks, 2);
}

#[test]
fn read_range_reads_in_steps_and_refuses_past_the_end() {
    // A length that cannot fit in memory is refused before any read.
    #[cfg(target_pointer_width = "32")]
    assert!(matches!(
        Slice(&[]).read_range(0..u64::MAX),
        Err(crate::error::Error::LimitExceeded(
            crate::diagnostic::Limit::Alloc
        ))
    ));
    let data: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
    assert_eq!(
        Slice(&data).read_range(10..150_000).unwrap(),
        &data[10..150_000]
    );
    assert_eq!(Slice(&data).read_range(5..5).unwrap(), Vec::<u8>::new());
    // Claiming far more than the input holds fails without allocating
    // it: as a length memory cannot address on 32-bit targets, at the
    // first step past the input's end on 64-bit ones.
    let expected = |err: &crate::error::Error| {
        if cfg!(target_pointer_width = "32") {
            matches!(
                err,
                crate::error::Error::LimitExceeded(crate::diagnostic::Limit::Alloc)
            )
        } else {
            matches!(err, crate::error::Error::Malformed { .. })
        }
    };
    assert!(
        Slice(&data)
            .read_range(0..u64::MAX)
            .is_err_and(|e| expected(&e))
    );
}
