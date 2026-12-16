use catplay_yuv::{Yuv420Buffer, Yuv420Layout};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (width, height) = (8, 8);
    let strides = [16, 8, 8];
    // The caller owns storage and chooses plane offsets and row padding.
    let mut storage = vec![0xa5; strides[0] * height + (strides[1] + strides[2]) * (height / 2)];
    let (y, uv) = storage.split_at_mut(strides[0] * height);
    let (u, v) = uv.split_at_mut(strides[1] * (height / 2));
    let mut view = Yuv420Buffer::from_planes(Yuv420Layout::i420(width, height), [y, u, v], strides)?;
    view.update(&[200, 30, 80, 255].repeat(width * height))?;
    println!(
        "I420 {}x{}, strides {:?}, first Y/U/V {:?}",
        width,
        height,
        view.strides(),
        view.yuv_slices().map(|plane| plane[0])
    );
    Ok(())
}
