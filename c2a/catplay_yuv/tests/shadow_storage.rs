use catplay_yuv::YuvShadowBuffer;

#[test]
fn allocation_is_zeroed_aligned_and_stable_across_moves() {
    for alignment in [64, 128, 256] {
        let mut buffer = YuvShadowBuffer::new_zeroed(12345, alignment).unwrap();
        let address = buffer.as_ref().as_ptr() as usize;
        assert_eq!(address % alignment, 0);
        assert_eq!(buffer.as_ref().len(), 12345usize.next_multiple_of(alignment));
        assert!(buffer.as_ref().iter().all(|&b| b == 0));
        buffer.as_mut().fill(42);
        let moved = Box::new(buffer);
        assert_eq!(moved.as_ref().as_ref().as_ptr() as usize, address);
        assert!(moved.as_ref().as_ref().iter().all(|&b| b == 42));
    }
}

#[test]
fn invalid_allocations_are_rejected_before_allocating() {
    for (size, alignment) in [(0, 128), (64, 0), (64, 96), (usize::MAX, 128), (isize::MAX as usize, 128)] {
        assert_eq!(
            YuvShadowBuffer::new_zeroed(size, alignment)
                .err()
                .unwrap()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
    }
}
