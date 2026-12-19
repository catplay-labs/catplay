#[test]
fn decoder_scratch_initialization_fits_small_stack() {
    std::thread::Builder::new()
        .stack_size(32768)
        .spawn(|| {
            let mut slot = Box::<catplay_opus::opus_decoder::DecoderScratch>::new_uninit();
            catplay_opus::opus_decoder::DecoderScratch::init_in_place(&mut slot);
        })
        .unwrap()
        .join()
        .unwrap();
}
