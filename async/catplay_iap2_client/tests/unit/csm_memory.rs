use super::{CsmStream, MAX_CSM_BUFFER};

#[test]
fn backing_allocation_stays_within_the_budget_through_growth_and_reuse() {
    let mut frame = vec![7; usize::from(u16::MAX)];
    frame[..6].copy_from_slice(&[0x40, 0x40, 0xff, 0xff, 0xfe, 0xd0]);
    let mut decoder = CsmStream::default();
    for _ in 0..2 {
        for chunk in frame.chunks(1000) {
            decoder.push(chunk).unwrap();
            assert_eq!(decoder.buffer.capacity(), MAX_CSM_BUFFER);
        }
        assert!(decoder.next().unwrap().is_some());
        assert!(decoder.next().unwrap().is_none());
        assert_eq!(decoder.buffer.capacity(), MAX_CSM_BUFFER);
    }
}
