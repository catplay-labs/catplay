use crate::entropy::Huffman;
use crate::{DecodeError as E, check_size};
pub(crate) const ZIG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56,
    57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];
#[derive(Clone, Copy, Default)]
pub(crate) struct Component {
    pub id: u8,
    pub h: usize,
    pub v: usize,
    pub qt: usize,
    pub dc: usize,
    pub ac: usize,
}
pub(crate) struct Header {
    pub width: usize,
    pub height: usize,
    pub components: Vec<Component>,
    pub scan: Vec<usize>,
    pub max_h: usize,
    pub max_v: usize,
    pub quant: [[i16; 64]; 4],
    pub dc: [Option<Huffman>; 4],
    pub ac: [Option<Huffman>; 4],
    pub restart: usize,
    pub start: usize,
}
fn word(b: &[u8], p: usize) -> Result<usize, E> {
    let v = b.get(p..p + 2).ok_or_else(|| E::invalid("short field"))?;
    Ok(u16::from_be_bytes([v[0], v[1]]) as usize)
}
pub(crate) fn parse(data: &[u8]) -> Result<Header, E> {
    if !data.starts_with(&[255, 216]) {
        return Err(E::invalid("SOI"));
    }
    let mut pos = 2;
    let mut h = Header {
        width: 0,
        height: 0,
        components: vec![],
        scan: vec![],
        max_h: 1,
        max_v: 1,
        quant: [[0; 64]; 4],
        dc: std::array::from_fn(|_| None),
        ac: std::array::from_fn(|_| None),
        restart: 0,
        start: 0,
    };
    let mut have_q = [false; 4];
    let mut frame = false;
    let mut rgb = false;
    loop {
        if data.get(pos) != Some(&255) {
            return Err(E::invalid("marker prefix"));
        }
        pos += 1;
        while data.get(pos) == Some(&255) {
            pos += 1;
        }
        let marker = *data.get(pos).ok_or_else(|| E::invalid("short marker"))?;
        pos += 1;
        if marker == 0xd9 {
            return Err(E::invalid("EOI before scan"));
        }
        if marker == 0 || marker == 0xd8 || (0xd0..=0xd7).contains(&marker) {
            return Err(E::invalid("unexpected marker"));
        }
        let len = word(data, pos)?;
        if len < 2 {
            return Err(E::invalid("segment length"));
        }
        let payload = data
            .get(pos + 2..pos + len)
            .ok_or_else(|| E::invalid("truncated segment"))?;
        pos += len;
        match marker {
            0xc0..=0xc2 => {
                if frame || payload.len() < 6 {
                    return Err(E::invalid("SOF"));
                }
                frame = true;
                h.height = word(payload, 1)?;
                h.width = word(payload, 3)?;
                check_size(h.width, h.height)?;
                if marker != 0xc0 || payload[0] != 8 {
                    return Err(E::unsupported("non-baseline8"));
                }
                let n = payload[5] as usize;
                if payload.len() != 6 + n * 3 {
                    return Err(E::invalid("SOF components"));
                }
                if n != 1 && n != 3 {
                    return Err(E::unsupported("component count"));
                }
                for i in 0..n {
                    let p = &payload[6 + 3 * i..9 + 3 * i];
                    let c = Component {
                        id: p[0],
                        h: (p[1] >> 4) as usize,
                        v: (p[1] & 15) as usize,
                        qt: p[2] as usize,
                        ..Component::default()
                    };
                    if c.h == 0 || c.v == 0 || c.h > 4 || c.v > 4 || c.qt > 3 || h.components.iter().any(|v| v.id == c.id) {
                        return Err(E::invalid("component"));
                    }
                    h.max_h = h.max_h.max(c.h);
                    h.max_v = h.max_v.max(c.v);
                    h.components.push(c);
                }
                if n == 1 {
                    h.components[0].h = 1;
                    h.components[0].v = 1;
                    h.max_h = 1;
                    h.max_v = 1;
                } else if !((h.components[0].h == 1 && h.components[0].v == 1) || (h.components[0].h == 2 && h.components[0].v == 2))
                    || h.components[1..].iter().any(|c| c.h != 1 || c.v != 1)
                {
                    return Err(E::unsupported("sampling"));
                }
            }
            0xdb => {
                let mut p = 0;
                while p < payload.len() {
                    let spec = payload[p];
                    p += 1;
                    if spec >> 4 != 0 {
                        return Err(E::unsupported("16-bit DQT"));
                    }
                    let id = (spec & 15) as usize;
                    if id > 3 || p + 64 > payload.len() {
                        return Err(E::invalid("DQT"));
                    }
                    for (i, &q) in payload[p..p + 64].iter().enumerate() {
                        if q == 0 {
                            return Err(E::invalid("zero quantizer"));
                        }
                        h.quant[id][ZIG[i] as usize] = q as i16;
                    }
                    have_q[id] = true;
                    p += 64;
                }
            }
            0xc4 => {
                let mut p = 0;
                while p < payload.len() {
                    let spec = payload[p];
                    p += 1;
                    let class = spec >> 4;
                    let id = (spec & 15) as usize;
                    if class > 1 || id > 3 || p + 16 > payload.len() {
                        return Err(E::invalid("DHT"));
                    }
                    let counts: &[u8; 16] = payload[p..p + 16].try_into().unwrap();
                    p += 16;
                    let n: usize = counts.iter().map(|&x| x as usize).sum();
                    let vals = payload
                        .get(p..p + n)
                        .ok_or_else(|| E::invalid("DHT values"))?;
                    p += n;
                    let table = Huffman::new(counts, vals).map_err(E::propagate)?;
                    if class == 0 {
                        h.dc[id] = Some(table);
                    } else {
                        h.ac[id] = Some(table);
                    }
                }
            }
            0xdd => {
                if payload.len() != 2 {
                    return Err(E::invalid("DRI"));
                }
                h.restart = word(payload, 0)?;
            }
            0xee => {
                if payload.starts_with(b"Adobe") && payload.len() >= 12 && payload[11] == 0 {
                    rgb = true;
                }
            }
            0xda => {
                if !frame || payload.is_empty() {
                    return Err(E::invalid("SOS before SOF"));
                }
                let n = payload[0] as usize;
                if payload.len() != 1 + n * 2 + 3 {
                    return Err(E::invalid("SOS length"));
                }
                if n != h.components.len() {
                    return Err(E::unsupported("non-interleaved scan"));
                }
                if payload[1 + 2 * n..] != [0, 63, 0] {
                    return Err(E::unsupported("scan parameters"));
                }
                if n == 3 && (rgb || h.components.iter().map(|c| c.id).eq(*b"RGB")) {
                    return Err(E::unsupported("RGB JPEG"));
                }
                for i in 0..n {
                    let id = payload[1 + 2 * i];
                    let index = h
                        .components
                        .iter()
                        .position(|c| c.id == id)
                        .ok_or_else(|| E::invalid("scan component"))?;
                    if h.scan.contains(&index) {
                        return Err(E::invalid("duplicate scan component"));
                    }
                    h.scan.push(index);
                    let t = payload[2 + 2 * i];
                    let c = &mut h.components[index];
                    c.dc = (t >> 4) as usize;
                    c.ac = (t & 15) as usize;
                    if c.dc > 3 || c.ac > 3 || h.dc[c.dc].is_none() || h.ac[c.ac].is_none() || !have_q[c.qt] {
                        return Err(E::invalid("missing tables"));
                    }
                }
                h.start = pos;
                return Ok(h);
            }
            0xe0..=0xef | 0xfe => {}
            _ => return Err(E::unsupported("marker")),
        }
    }
}
