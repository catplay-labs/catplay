//! Byte-wise fallback for unaligned input, incomplete blocks and the last odd row.

pub(super) fn rows(top: &[u8], bottom: &[u8], y0: &mut [u8], y1: &mut [u8], u: &mut [u8], v: &mut [u8]) {
    y_row(top, y0);
    y_row(bottom, y1);
    uv_row(top, bottom, u, v);
}

pub(super) fn y_row(src: &[u8], dst: &mut [u8]) {
    for (rgba, y) in src.as_chunks::<4>().0.iter().zip(dst) {
        let r = u32::from(rgba[0]);
        let g = u32::from(rgba[1]);
        let b = u32::from(rgba[2]);
        *y = ((66 * r + 129 * g + 25 * b + 0x1080) >> 8) as u8;
    }
}

#[inline]
fn chroma(r: u32, g: u32, b: u32) -> (u8, u8) {
    // Both biased numerators remain positive for every averaged u8 input.
    let u = (32768 + 112 * b - 74 * g - 38 * r) >> 8;
    let v = (32768 + 112 * r - 94 * g - 18 * b) >> 8;
    (u as u8, v as u8)
}

pub(super) fn uv_row(top: &[u8], bottom: &[u8], u: &mut [u8], v: &mut [u8]) {
    let (top_pairs, top) = top.as_chunks::<8>();
    let (bottom_pairs, bottom) = bottom.as_chunks::<8>();
    let mut outputs = u.iter_mut().zip(v);
    for ((top, bottom), (u, v)) in top_pairs.iter().zip(bottom_pairs).zip(outputs.by_ref()) {
        let r = (u32::from(top[0]) + u32::from(top[4]) + u32::from(bottom[0]) + u32::from(bottom[4]) + 2) >> 2;
        let g = (u32::from(top[1]) + u32::from(top[5]) + u32::from(bottom[1]) + u32::from(bottom[5]) + 2) >> 2;
        let b = (u32::from(top[2]) + u32::from(top[6]) + u32::from(bottom[2]) + u32::from(bottom[6]) + 2) >> 2;
        (*u, *v) = chroma(r, g, b);
    }

    // The common walker supplies exact RGBA rows; a remaining pixel is the
    // odd right edge and is repeated horizontally before rounding the average.
    if let ([tr, tg, tb, _], [br, bg, bb, _], Some((u, v))) = (top, bottom, outputs.next()) {
        let r = (u32::from(*tr) + u32::from(*br) + 1) >> 1;
        let g = (u32::from(*tg) + u32::from(*bg) + 1) >> 1;
        let b = (u32::from(*tb) + u32::from(*bb) + 1) >> 1;
        (*u, *v) = chroma(r, g, b);
    }
}
