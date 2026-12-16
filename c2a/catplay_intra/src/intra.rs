use super::types::Macroblock;
#[path = "transform.rs"]
mod transform;
use transform::Quantizer;

type Samples<const N: usize> = [[u8; N]; N];

// Word reduction avoids byte-at-a-time memcmp on scalar targets.
#[inline]
fn uniform(samples: &[u8], value: u8) -> bool {
    let (words, tail) = samples.as_chunks::<4>();
    let word = u32::from_ne_bytes([value; 4]);
    words
        .iter()
        .fold(0, |diff, &v| diff | (u32::from_ne_bytes(v) ^ word))
        == 0
        && tail.iter().all(|&v| v == value)
}

struct Plane<'a, const N: usize> {
    source: &'a [u8],
    width: usize,
    height: usize,
    // Raster order needs only the bottom of the previous row of macroblocks
    // and the right edge of the macroblock immediately to the left.
    top: Vec<u8>,
    left: [u8; N],
    corner: u8,
}

impl<'a, const N: usize> Plane<'a, N> {
    fn new(source: &'a [u8], width: usize, height: usize) -> Self {
        let stride = width.next_multiple_of(N);
        Self {
            source,
            width,
            height,
            top: vec![128; stride],
            left: [128; N],
            corner: 128,
        }
    }

    fn copy_source_block(&self, x: usize, y: usize, dst: &mut Samples<N>) {
        if x + N <= self.width && y + N <= self.height {
            // Validate the full band once, then split it into disjoint rows.
            let width = self.width;
            let band_len = width.checked_mul(N).unwrap();
            let start = y * width;
            let mut band = &self.source[start..][..band_len];
            for dst_row in dst {
                let (row, rest) = band.split_at(width);
                band = rest;
                *dst_row = row[x..x + N].try_into().unwrap();
            }
            return;
        }
        let count = (self.width - x).min(N);
        for (dy, dst_row) in dst.iter_mut().enumerate() {
            let start = (y + dy).min(self.height - 1) * self.width + x;
            let source = &self.source[start..start + count];
            dst_row[..count].copy_from_slice(source);
            dst_row[count..].fill(source[count - 1]);
        }
    }

    // Check an interior block without building a predictor or copying samples.
    // The top, left and corner samples must also stay unchanged for its neighbors.
    fn matches_flat(&self, x: usize, y: usize) -> bool {
        if self.left[0] != self.corner || x + N > self.width || y + N > self.height {
            return false;
        }
        let matches = |row: &[u8]| uniform(row, self.corner);
        if !matches(&self.left) || !matches(&self.top[x..x + N]) {
            return false;
        }
        let band = &self.source[y * self.width..(y + N) * self.width];
        band.chunks_exact(self.width)
            .all(|row| matches(&row[x..x + N]))
    }

    fn edges(&self, x: usize, y: usize) -> Edges<N> {
        Edges {
            top: self.top[x..x + N].try_into().unwrap(),
            left: self.left,
            corner: self.corner,
            has_top: y > 0,
            has_left: x > 0,
        }
    }

    fn store(&mut self, x: usize, block: &Samples<N>) {
        // The next macroblock needs the old top-right sample as its top-left.
        self.corner = self.top[x + N - 1];
        self.top[x..x + N].copy_from_slice(&block[N - 1]);
        self.left = std::array::from_fn(|i| block[i][N - 1]);
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Vertical,
    Horizontal,
    Dc,
    Plane,
}

impl Mode {
    fn code(self, chroma: bool) -> u8 {
        match (self, chroma) {
            (Self::Vertical, false) | (Self::Dc, true) => 0,
            (Self::Horizontal, _) => 1,
            (Self::Dc, false) | (Self::Vertical, true) => 2,
            (Self::Plane, _) => 3,
        }
    }
}

// Keep row starts word-aligned, like Prediction::samples, so copying
// vertical predictors can use word loads and stores on strict-alignment CPUs.
#[repr(C, align(4))]
struct Edges<const N: usize> {
    top: [u8; N],
    left: [u8; N],
    corner: u8,
    has_top: bool,
    has_left: bool,
}

impl<const N: usize> Edges<N> {
    fn modes(&self) -> &'static [Mode] {
        use Mode::*;
        match (self.has_top, self.has_left) {
            (false, false) => &[Dc],
            (true, false) => &[Dc, Vertical],
            (false, true) => &[Dc, Horizontal],
            (true, true) => &[Vertical, Horizontal, Dc, Plane],
        }
    }

    fn luma_dc(&self) -> u8 {
        let top = if self.has_top { sum(&self.top) } else { 0 };
        let left = if self.has_left { sum(&self.left) } else { 0 };
        let count = N as i32 * (self.has_top as i32 + self.has_left as i32);
        if count == 0 {
            128
        } else {
            ((top + left + count / 2) / count) as u8
        }
    }

    // Keep the row loops separate from visit_frame to limit register pressure.
    #[inline(never)]
    fn score(&self, src: &Samples<N>, mode: Mode, limit: u32) -> u32 {
        match mode {
            Mode::Vertical => sad_until(src, limit, |_| self.top),
            Mode::Horizontal => sad_until(src, limit, |y| [self.left[y]; N]),
            Mode::Dc if N == 16 => {
                let dc = self.luma_dc();
                sad_until(src, limit, |_| [dc; N])
            }
            Mode::Plane => sad_until(src, limit, self.plane_rows()),
            Mode::Dc => sad_until(src, limit, self.chroma_dc_rows()),
        }
    }

    #[inline(always)]
    fn predict_into(&self, mode: Mode, out: &mut Samples<N>) {
        match mode {
            Mode::Vertical => out.fill(self.top),
            Mode::Horizontal => {
                for (row, &value) in out.iter_mut().zip(&self.left) {
                    row.fill(value);
                }
            }
            Mode::Dc if N == 8 => fill_rows(out, self.chroma_dc_rows()),
            Mode::Dc => out.fill([self.luma_dc(); N]),
            Mode::Plane => fill_rows(out, self.plane_rows()),
        }
    }

    fn plane_rows(&self) -> impl Fn(usize) -> [u8; N] {
        let half = N / 2;
        let slope = |edge: &[u8; N]| {
            let mut diff = half as i32 * (i32::from(edge[N - 1]) - i32::from(self.corner));
            for i in 1..half {
                diff += i as i32 * (i32::from(edge[half - 1 + i]) - i32::from(edge[half - 1 - i]));
            }
            if N == 8 { (17 * diff + 16) >> 5 } else { (5 * diff + 32) >> 6 }
        };
        let b = slope(&self.top);
        let c = slope(&self.left);
        let a = 16 * (i32::from(self.top[N - 1]) + i32::from(self.left[N - 1]));
        let origin = a + 16 - (half as i32 - 1) * (b + c);
        move |y| std::array::from_fn(|x| ((origin + x as i32 * b + y as i32 * c) >> 5).clamp(0, 255) as u8)
    }

    // Each half of a chroma DC block repeats one row four times.
    fn chroma_dc_rows(&self) -> impl Fn(usize) -> [u8; N] {
        let top = [sum(&self.top[..4]), sum(&self.top[4..])];
        let left = [sum(&self.left[..4]), sum(&self.left[4..])];
        let mut rows = [[0; N]; 2];
        for by in 0..2 {
            for bx in 0..2 {
                let value = match (self.has_top, self.has_left) {
                    (true, true) if bx == by => (top[bx] + left[by] + 4) >> 3,
                    (true, true) if bx == 1 => (top[bx] + 2) >> 2,
                    (true, true) | (false, true) => (left[by] + 2) >> 2,
                    (true, false) => (top[bx] + 2) >> 2,
                    (false, false) => 128,
                };
                rows[by][4 * bx..4 * bx + 4].fill(value as u8);
            }
        }
        move |y| rows[y / 4]
    }
}

fn fill_rows<const N: usize>(out: &mut Samples<N>, row: impl Fn(usize) -> [u8; N]) {
    for (y, r) in out.iter_mut().enumerate() {
        *r = row(y);
    }
}

fn sum(pixels: &[u8]) -> i32 {
    pixels.iter().map(|&v| i32::from(v)).sum()
}

// A partial SAD is enough to reject an equal or more expensive mode.
#[inline]
fn sad_until<const N: usize>(source: &Samples<N>, limit: u32, prediction: impl Fn(usize) -> [u8; N]) -> u32 {
    let mut total = 0;
    for (y, row) in source.iter().enumerate() {
        let pred = prediction(y);
        let distance = row
            .iter()
            .zip(&pred)
            .map(|(&s, &t)| u16::from(s.abs_diff(t)))
            .sum::<u16>();
        total += u32::from(distance);
        if total >= limit {
            break;
        }
    }
    total
}

#[repr(C, align(4))]
struct Prediction<const N: usize, const PLANES: usize> {
    samples: [Samples<N>; PLANES],
    code: u8,
    exact: [bool; PLANES],
}

impl<const N: usize, const PLANES: usize> Prediction<N, PLANES> {
    fn new() -> Self {
        Self {
            code: 0,
            samples: [[[0; N]; N]; PLANES],
            exact: [false; PLANES],
        }
    }

    fn predict(&mut self, source: &[Samples<N>; PLANES], edges: &[Edges<N>; PLANES], lambda: u32) {
        // If both edges and their corner share a value, even plane mode is flat.
        // All four modes then predict the same samples and code zero is cheapest.
        if edges[0].has_top
            && edges[0].has_left
            && edges
                .iter()
                .all(|edge| uniform(&edge.top, edge.corner) && uniform(&edge.left, edge.corner))
        {
            self.code = 0;
            for p in 0..PLANES {
                self.samples[p].fill(edges[p].top);
                self.exact[p] = uniform(source[p].as_flattened(), edges[p].corner);
            }
            return;
        }
        // Score candidate rows without building or copying whole blocks.
        // Materialize only the winning mode, reusing the buffers across macroblocks.
        let mut best_mode = Mode::Dc;
        let mut exact = [false; PLANES];
        let mut best_cost = u32::MAX;
        for &mode in edges[0].modes() {
            let code = mode.code(N == 8);
            // With subme=0 x264 uses SAD plus the unsigned Exp-Golomb mode length.
            let mut cost = lambda * [1, 3, 3, 5][usize::from(code)];
            // SAD is nonnegative, and an equal cost retains the earlier mode.
            if cost >= best_cost {
                continue;
            }
            let mut distortion = [0; PLANES];
            for p in 0..PLANES {
                distortion[p] = edges[p].score(&source[p], mode, best_cost - cost);
                cost += distortion[p];
                if cost >= best_cost {
                    break;
                }
            }
            if cost < best_cost {
                best_mode = mode;
                exact = distortion.map(|d| d == 0);
                best_cost = cost;
                if best_cost == lambda {
                    break;
                }
            }
        }
        self.code = best_mode.code(N == 8);
        self.exact = exact;
        for (edge, dst) in edges.iter().zip(&mut self.samples) {
            edge.predict_into(best_mode, dst);
        }
    }
}

const LAMBDA: [u32; 52] = [
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 6, 6, 7, 8, 9, 10, 11, 13, 14, 16, 18, 20, 23, 25, 29,
    32, 36, 40, 45, 51, 57, 64, 72, 81, 91,
];

fn chroma_qp(qp: u8) -> u8 {
    const HIGH: [u8; 22] = [
        29, 30, 31, 32, 32, 33, 34, 34, 35, 35, 36, 36, 37, 37, 37, 38, 38, 38, 39, 39, 39, 39,
    ];
    if qp < 30 { qp } else { HIGH[usize::from(qp - 30)] }
}

pub(super) fn visit_frame<E>(
    y: &[u8],
    u: &[u8],
    v: &[u8],
    width: usize,
    height: usize,
    qp: u8,
    mut visit: impl FnMut(&Macroblock) -> Result<(), E>,
) -> Result<(), E> {
    let mut luma = Plane::new(y, width, height);
    let mut chroma = [u, v].map(|s| Plane::new(s, width / 2, height / 2));
    let luma_quant = Quantizer::new(qp);
    let chroma_quant = Quantizer::new(chroma_qp(qp));
    let lambda = LAMBDA[usize::from(qp)];
    let flat = Macroblock {
        exact: true,
        ..Macroblock::default()
    };
    let mut luma_prediction = Prediction::new();
    let mut chroma_prediction = Prediction::new();
    let mut source = [[[0; 16]; 16]; 1];
    let mut chroma_source = [[[0; 8]; 8]; 2];
    for y in (0..height).step_by(16) {
        for x in (0..width).step_by(16) {
            // With identical edges and pixels all modes tie on distortion.
            // Mode zero has the lowest cost for both luma and chroma.
            if x != 0 && y != 0 && luma.matches_flat(x, y) && chroma.iter().all(|p| p.matches_flat(x / 2, y / 2)) {
                visit(&flat)?;
                continue;
            }
            luma.copy_source_block(x, y, &mut source[0]);
            luma_prediction.predict(&source, &[luma.edges(x, y)], lambda);
            let cx = x / 2;
            let cy = y / 2;
            for (plane, dst) in chroma.iter().zip(&mut chroma_source) {
                plane.copy_source_block(cx, cy, dst);
            }
            chroma_prediction.predict(&chroma_source, &chroma.each_ref().map(|p| p.edges(cx, cy)), lambda);
            let mut mb = Macroblock {
                luma_mode: luma_prediction.code,
                chroma_mode: chroma_prediction.code,
                exact: luma_prediction.exact[0] && chroma_prediction.exact == [true; 2],
                ..Macroblock::default()
            };
            // A zero SAD leaves both the predictor and the default zero coefficients unchanged.
            if !luma_prediction.exact[0] {
                transform::encode_luma(
                    &source[0],
                    &mut luma_prediction.samples[0],
                    &luma_quant,
                    &mut mb.luma_dc,
                    &mut mb.luma_ac,
                );
            }
            luma.store(x, &luma_prediction.samples[0]);
            for p in 0..2 {
                if !chroma_prediction.exact[p] {
                    transform::encode_chroma(
                        &chroma_source[p],
                        &mut chroma_prediction.samples[p],
                        &chroma_quant,
                        &mut mb.chroma_dc[p],
                        &mut mb.chroma_ac[p],
                    );
                }
                chroma[p].store(cx, &chroma_prediction.samples[p]);
            }
            visit(&mb)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render<const N: usize>(edge: &Edges<N>, mode: Mode) -> Samples<N> {
        let mut pixels = [[0; N]; N];
        edge.predict_into(mode, &mut pixels);
        pixels
    }

    #[test]
    fn bounded_sad_preserves_the_full_search_winner() {
        fn check<const N: usize, const P: usize>() {
            let mut prediction = Prediction::<N, P>::new();
            for seed in 0..64usize {
                let edges: [Edges<N>; P] = std::array::from_fn(|p| Edges {
                    top: std::array::from_fn(|x| (x * 53 + seed * 83 + p * 13) as u8),
                    left: std::array::from_fn(|y| (y * 71 + seed * 47 + p * 31) as u8),
                    corner: (seed * 67) as u8,
                    has_top: seed & 1 != 0,
                    has_left: seed & 2 != 0,
                });
                let source = std::array::from_fn(|p| {
                    let mut pixels = render(&edges[p], edges[p].modes()[(seed / 4) % edges[p].modes().len()]);
                    for i in 0..(seed / 16) * (p + 1) {
                        pixels[(i * 3 + seed) % N][(i * 7 + seed / 2) % N] ^= 123;
                    }
                    pixels
                });
                for lambda in [1, 4, 91] {
                    let mut best = u32::MAX;
                    let mut expected = Prediction::<N, P>::new();
                    for &mode in edges[0].modes() {
                        let code = mode.code(N == 8);
                        let samples = std::array::from_fn(|p| render(&edges[p], mode));
                        let mut cost = lambda * [1, 3, 3, 5][usize::from(code)];
                        for p in 0..P {
                            let full: u32 = source[p]
                                .as_flattened()
                                .iter()
                                .zip(samples[p].as_flattened())
                                .map(|(&s, &t)| u32::from(s.abs_diff(t)))
                                .sum();
                            for budget in [1, full.max(1), full + 1] {
                                assert_eq!(edges[p].score(&source[p], mode, budget).min(budget), full.min(budget));
                            }
                            cost += full;
                        }
                        if cost < best {
                            best = cost;
                            expected.code = code;
                            expected.exact = std::array::from_fn(|p| source[p] == samples[p]);
                            expected.samples = samples;
                        }
                    }
                    prediction.predict(&source, &edges, lambda);
                    assert_eq!(prediction.code, expected.code);
                    assert_eq!(prediction.exact, expected.exact);
                    assert_eq!(prediction.samples, expected.samples);
                }
            }
        }
        check::<8, 2>();
        check::<16, 1>();
    }

    fn prepare_frame(y: &[u8], u: &[u8], v: &[u8], width: usize, height: usize, qp: u8) -> Vec<Macroblock> {
        let mut blocks = Vec::new();
        visit_frame(y, u, v, width, height, qp, |mb| {
            blocks.push(mb.clone());
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap();
        blocks
    }

    #[test]
    fn flat_shortcut_checks_every_pixel_and_neighbor() {
        fn check<const N: usize>() {
            let width = 2 * N + 1;
            let mut source = vec![37; 2 * N * width + 1];
            fn flat<const N: usize>(pixels: &[u8]) -> Plane<'_, N> {
                let width = 2 * N + 1;
                let mut plane = Plane::<N>::new(pixels, width, 2 * N);
                plane.corner = 37;
                plane.left.fill(37);
                plane.top.fill(37);
                plane
            }
            for row in 0..N {
                for col in 0..N {
                    let i = 1 + (N + row) * width + N + col;
                    source[i] ^= 128;
                    assert!(!flat::<N>(&source[1..]).matches_flat(N, N));
                    source[i] ^= 128;
                }
            }
            let mut plane = flat::<N>(&source[1..]);
            assert!(plane.matches_flat(N, N));
            assert!(!plane.matches_flat(N + 2, N));
            assert!(!plane.matches_flat(N, N + 1));
            for i in 0..N {
                plane.left[i] ^= 1;
                assert!(!plane.matches_flat(N, N));
                plane.left[i] ^= 1;
                plane.top[N + i] ^= 1;
                assert!(!plane.matches_flat(N, N));
                plane.top[N + i] ^= 1;
            }
            plane.corner ^= 1;
            assert!(!plane.matches_flat(N, N));
        }
        check::<8>();
        check::<16>();
    }

    #[test]
    fn source_copy_repeats_edges_for_each_remainder() {
        fn check<const N: usize>() {
            let mut actual = [[211; N]; N];
            for w in 1..=2 * N {
                for h in 1..=2 * N {
                    let source: Vec<_> = (0..w * h).map(|i| (i * 37 + i / w * 11) as u8).collect();
                    let plane = Plane::<N>::new(&source, w, h);
                    for y in (0..h).step_by(N) {
                        for x in (0..w).step_by(N) {
                            let expected: Samples<N> =
                                std::array::from_fn(|dy| std::array::from_fn(|dx| source[(y + dy).min(h - 1) * w + (x + dx).min(w - 1)]));
                            plane.copy_source_block(x, y, &mut actual);
                            assert_eq!(actual, expected, "{w}x{h} at ({x}, {y})");
                        }
                    }
                }
            }
        }
        check::<8>();
        check::<16>();
    }

    #[test]
    fn equal_luma_cost_on_left_boundary_keeps_dc_before_horizontal() {
        let edges = Edges::<16> {
            top: [128; 16],
            left: std::array::from_fn(|i| if i % 2 == 0 { 0 } else { 254 }),
            corner: 128,
            has_left: true,
            has_top: false,
        };
        let source = std::array::from_fn(|y| std::array::from_fn(|x| (63 + 127 * (y % 2) + x % 2) as u8));
        assert_eq!(edges.score(&source, Mode::Dc, u32::MAX), 16_256);
        assert_eq!(edges.score(&source, Mode::Horizontal, u32::MAX), 16_256);
        let mut prediction = Prediction::new();
        prediction.predict(&[source], &[edges], 91);
        assert_eq!(prediction.code, 2);
        assert_eq!(prediction.exact, [false]);
    }

    #[test]
    fn chroma_plane_uses_corner_and_tracks_each_planes_residual() {
        let edges: [Edges<8>; 2] = std::array::from_fn(|_| Edges {
            top: [128; 8],
            left: [128; 8],
            corner: 0,
            has_top: true,
            has_left: true,
        });
        let mut source = edges.each_ref().map(|edge| render(edge, Mode::Plane));
        source[1][0][0] ^= 1;
        let mut prediction = Prediction::new();
        prediction.predict(&source, &edges, 1);
        assert_eq!(prediction.code, 3);
        assert_eq!(prediction.exact, [true, false]);
    }

    #[test]
    fn solid_frame_uses_only_dc_then_predicts_from_reconstruction() {
        let blocks = prepare_frame(&[16; 32 * 32], &[64; 16 * 16], &[192; 16 * 16], 32, 32, 23);
        assert_eq!(blocks.len(), 4);
        let first = &blocks[0];
        assert_eq!((first.luma_mode, first.chroma_mode), (2, 0));
        assert_eq!(first.luma_dc[0], -199);
        assert_eq!(&first.luma_dc[1..], &[0; 15]);
        assert_eq!(first.chroma_dc, [[-57, 0, 0, 0], [57, 0, 0, 0]]);
        for block in &blocks {
            assert_eq!(block.luma_ac, [[0; 16]; 16]);
            assert_eq!(block.chroma_ac, [[[0; 16]; 4]; 2]);
        }
        for block in &blocks[1..] {
            assert_eq!(block.luma_dc, [0; 16]);
            assert_eq!(block.chroma_dc, [[0; 4]; 2]);
        }
    }

    #[test]
    fn horizontal_gradient_places_ac_at_horizontal_scan_position() {
        let line = [0, 32, 64, 96].repeat(4);
        let y = line.repeat(16);
        let blocks = prepare_frame(&y, &[128; 64], &[128; 64], 16, 16, 23);
        let ac = &blocks[0].luma_ac[0];
        // The horizontal 4-point transform produces -224 and -32 in frequencies 1 and 3;
        // the vertical transform multiplies by four. Both have the same quantizer scale.
        assert_eq!(ac, &[0, -15, 0, 0, 0, 0, -2, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn partial_macroblocks_repeat_last_pixel_and_last_row() {
        let y = (0..18 * 18).map(|i| (i * 37) as u8).collect::<Vec<_>>();
        let uv = (0..9 * 9).map(|i| (i * 17) as u8).collect::<Vec<_>>();
        let extend = |values: &[u8], size: usize, target: usize| {
            (0..target * target)
                .map(|i| values[(i / target).min(size - 1) * size + (i % target).min(size - 1)])
                .collect::<Vec<_>>()
        };
        let padded_y = extend(&y, 18, 32);
        let padded_uv = extend(&uv, 9, 16);
        let visible = prepare_frame(&y, &uv, &uv, 18, 18, 23);
        let padded = prepare_frame(&padded_y, &padded_uv, &padded_uv, 32, 32, 23);
        assert_eq!(visible.len(), 4);
        for (a, b) in visible.iter().zip(padded) {
            assert_eq!((a.luma_mode, a.chroma_mode), (b.luma_mode, b.chroma_mode));
            assert_eq!(a.luma_dc, b.luma_dc);
            assert_eq!(a.chroma_dc, b.chroma_dc);
            assert_eq!(a.luma_ac, b.luma_ac);
            assert_eq!(a.chroma_ac, b.chroma_ac);
        }
    }
}
