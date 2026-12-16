//! Allocation-free AAC Huffman section selection.

use crate::bitwriter::{BitError, BitSink};
use crate::huffman::{HuffmanError, counts_with_maximum, escape_bits};

pub const MAX_BANDS_PER_GROUP: usize = 51;
/// Eight short-window groups of fifteen scale-factor bands.
pub const MAX_GROUPED_BANDS: usize = 120;
const INVALID_BITS: i32 = 0x1fff_ffff;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SectionError {
    InvalidLayout,
    UnsupportedBook,
    Huffman(HuffmanError),
    Bits(BitError),
}
impl From<HuffmanError> for SectionError {
    fn from(value: HuffmanError) -> Self {
        Self::Huffman(value)
    }
}
impl From<BitError> for SectionError {
    fn from(value: BitError) -> Self {
        Self::Bits(value)
    }
}

/// Offsets address the grouped quantized spectrum, including inactive bands.
#[derive(Clone, Copy, Debug)]
pub struct BandLayout<'a> {
    pub offsets: &'a [usize],
    pub bands_per_group: usize,
    pub max_sfb_per_group: usize,
    pub short: bool,
}
impl BandLayout<'_> {
    pub fn band_count(self) -> usize {
        self.offsets.len().saturating_sub(1)
    }
    pub fn validate(self, spectrum_length: usize) -> Result<usize, SectionError> {
        let bands = self.band_count();
        if self.offsets.is_empty()
            || self.bands_per_group == 0
            || self.bands_per_group > MAX_BANDS_PER_GROUP
            || bands == 0
            || bands > MAX_GROUPED_BANDS
            || !bands.is_multiple_of(self.bands_per_group)
            || self.max_sfb_per_group > self.bands_per_group
            || self.offsets[0] != 0
            || self.offsets[bands] > spectrum_length
        {
            return Err(SectionError::InvalidLayout);
        }
        let groups = bands / self.bands_per_group;
        if (!self.short && groups != 1) || (self.short && (groups > 8 || self.bands_per_group > 15)) {
            return Err(SectionError::InvalidLayout);
        }
        for pair in self.offsets.windows(2) {
            if pair[1] < pair[0] || (pair[1] - pair[0]) % 4 != 0 {
                return Err(SectionError::InvalidLayout);
            }
        }
        Ok(groups)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Section {
    pub codebook: u8,
    pub start: usize,
    pub count: usize,
    /// Spectral plus section-header bits; zero for PNS/intensity, matching FDK.
    pub bits: usize,
}

#[derive(Clone, Debug)]
pub struct SectionPlan {
    entries: [Section; MAX_GROUPED_BANDS],
    count: usize,
    pub groups: usize,
    pub bands_per_group: usize,
    pub max_sfb_per_group: usize,
    pub short: bool,
    pub huffman_bits: usize,
    pub side_bits: usize,
    pub first_scalefactor_band: usize,
}
impl Default for SectionPlan {
    fn default() -> Self {
        Self::new()
    }
}
impl SectionPlan {
    pub const fn new() -> Self {
        Self {
            entries: [Section {
                codebook: 0,
                start: 0,
                count: 0,
                bits: 0,
            }; MAX_GROUPED_BANDS],
            count: 0,
            groups: 0,
            bands_per_group: 0,
            max_sfb_per_group: 0,
            short: false,
            huffman_bits: 0,
            side_bits: 0,
            first_scalefactor_band: 0,
        }
    }
    pub fn sections(&self) -> &[Section] {
        &self.entries[..self.count]
    }
    pub fn band_count(&self) -> usize {
        self.groups * self.bands_per_group
    }
}

/// Reusable caller-owned workspace; does not allocate or retain spectrum data.
pub struct SectionScratch {
    costs: [[i32; 12]; MAX_BANDS_PER_GROUP],
    entries: [Section; MAX_BANDS_PER_GROUP],
    gains: [i32; MAX_BANDS_PER_GROUP],
}
impl Default for SectionScratch {
    fn default() -> Self {
        Self::new()
    }
}
impl SectionScratch {
    pub const fn new() -> Self {
        Self {
            costs: [[0; 12]; MAX_BANDS_PER_GROUP],
            entries: [Section {
                codebook: 0,
                start: 0,
                count: 0,
                bits: 0,
            }; MAX_BANDS_PER_GROUP],
            gains: [0; MAX_BANDS_PER_GROUP],
        }
    }
}

pub const fn section_side_bits(count: usize, short: bool) -> usize {
    if short { 4 + 3 * (count / 7 + 1) } else { 4 + 5 * (count / 31 + 1) }
}

fn best_book(costs: &[i32; 12]) -> (i32, u8) {
    let mut best = INVALID_BITS;
    let mut book = 0;
    for (index, &cost) in costs.iter().enumerate() {
        if cost < best {
            best = cost;
            book = index as u8;
        }
    }
    (best, book)
}
fn merge_costs(scratch: &mut SectionScratch, left: usize, right: usize) {
    for book in 0..12 {
        scratch.costs[left][book] = (scratch.costs[left][book] + scratch.costs[right][book]).min(INVALID_BITS);
    }
}
fn merge_gain(scratch: &SectionScratch, left: usize, right: usize, short: bool) -> i32 {
    let a = scratch.entries[left];
    let b = scratch.entries[right];
    if a.codebook >= 13 || b.codebook >= 13 {
        return -1;
    }
    let mut spectrum = INVALID_BITS;
    for book in 0..12 {
        spectrum = spectrum.min(scratch.costs[left][book] + scratch.costs[right][book]);
    }
    (a.bits + b.bits) as i32 - section_side_bits(a.count + b.count, short) as i32 - spectrum
}

/// Choose the same spectral books and greedy section merges as FDK's dyn_bits.
/// `forced_books` is absent or contains 0 (automatic), 13 (PNS), 14/15 (intensity).
/// Those tools require their corresponding scale-factor values in the writer.
pub fn select_sections(
    spectrum: &[i16],
    layout: BandLayout<'_>,
    forced_books: Option<&[u8]>,
    plan: &mut SectionPlan,
    scratch: &mut SectionScratch,
) -> Result<(), SectionError> {
    select_with_budget(spectrum, layout, forced_books, plan, scratch, usize::MAX)?;
    Ok(())
}

// The encoder only needs to know that an unsuccessful trial is too big.
// Merging bands can never beat the sum of their individual minimum costs.
pub(crate) fn select_with_budget(
    spectrum: &[i16],
    layout: BandLayout<'_>,
    forced_books: Option<&[u8]>,
    plan: &mut SectionPlan,
    scratch: &mut SectionScratch,
    budget_bits: usize,
) -> Result<bool, SectionError> {
    let groups = layout.validate(spectrum.len())?;
    if let Some(forced) = forced_books {
        if forced.len() < layout.band_count() {
            return Err(SectionError::InvalidLayout);
        }
        for &book in &forced[..layout.band_count()] {
            if book != 0 && !(13..=15).contains(&book) {
                return Err(SectionError::UnsupportedBook);
            }
        }
    }
    plan.count = 0;
    plan.groups = groups;
    plan.bands_per_group = layout.bands_per_group;
    plan.max_sfb_per_group = layout.max_sfb_per_group;
    plan.short = layout.short;
    plan.huffman_bits = 0;
    plan.side_bits = 0;
    plan.first_scalefactor_band = 0;
    let max_sfb = layout.max_sfb_per_group;
    if max_sfb == 0 {
        return Ok(true);
    }
    for group in 0..groups {
        let base = group * layout.bands_per_group;
        let mut minimum = plan.huffman_bits + plan.side_bits;
        for band in 0..max_sfb {
            let index = base + band;
            let lines = &spectrum[layout.offsets[index]..layout.offsets[index + 1]];
            let maximum = lines.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
            let forced = forced_books.map_or(0, |f| f[index]);
            // Zero bands need costs only once per run. Above 12 the
            // escape book is the only choice. Preserve validation for
            // forced codebooks and arbitrarily large public input slices.
            let (bits, book) = if forced == 0 && maximum == 0 {
                (0, 0)
            } else if forced == 0 && (13..=8191).contains(&maximum) && lines.len() <= 1024 {
                let bits = escape_bits(lines) as i32;
                scratch.costs[band].fill(INVALID_BITS);
                scratch.costs[band][11] = bits;
                (bits, 11)
            } else {
                let counts = counts_with_maximum(lines, maximum)?;
                for (book, cost) in counts.iter().enumerate() {
                    scratch.costs[band][book] = cost.map_or(INVALID_BITS, |x| x as i32);
                }
                if forced == 0 {
                    best_book(&scratch.costs[band])
                } else {
                    (0, forced)
                }
            };
            if bits == INVALID_BITS {
                return Err(SectionError::UnsupportedBook);
            }
            minimum += bits as usize;
            if minimum > budget_bits {
                return Ok(false);
            }
            scratch.entries[band] = Section {
                codebook: book,
                start: band,
                count: 1,
                bits: bits as usize,
            };
        }
        // Stage 1: coalesce adjacent bands whose individually best book agrees.
        let mut start = 0;
        while start < max_sfb {
            let mut end = start + 1;
            while end < max_sfb && scratch.entries[start].codebook == scratch.entries[end].codebook {
                scratch.entries[start].count += 1;
                scratch.entries[start].bits += scratch.entries[end].bits;
                if scratch.entries[start].codebook != 0 {
                    merge_costs(scratch, start, end);
                }
                end += 1;
            }
            if scratch.entries[start].codebook == 0 {
                let lines = &spectrum[layout.offsets[base + start]..layout.offsets[base + end]];
                let counts = counts_with_maximum(lines, 0)?;
                for (book, cost) in counts.iter().enumerate() {
                    scratch.costs[start][book] = cost.map_or(INVALID_BITS, |x| x as i32);
                }
            }
            scratch.entries[start].bits += section_side_bits(end - start, layout.short);
            scratch.entries[end - 1].start = start;
            start = end;
        }
        // Stage 2: choose the largest positive merge gain, preserving FDK ties.
        let mut index = 0;
        while index + scratch.entries[index].count < max_sfb {
            let next = index + scratch.entries[index].count;
            scratch.gains[index] = merge_gain(scratch, index, next, layout.short);
            index = next;
        }
        loop {
            let mut best = 0;
            let mut best_index = 0;
            index = 0;
            while index + scratch.entries[index].count < max_sfb {
                if scratch.gains[index] > best {
                    best = scratch.gains[index];
                    best_index = index;
                }
                index += scratch.entries[index].count;
            }
            if best <= 0 {
                break;
            }
            let next = best_index + scratch.entries[best_index].count;
            scratch.entries[best_index].count += scratch.entries[next].count;
            scratch.entries[best_index].bits = scratch.entries[best_index].bits + scratch.entries[next].bits - best as usize;
            merge_costs(scratch, best_index, next);
            if best_index != 0 {
                let previous = scratch.entries[best_index - 1].start;
                scratch.gains[previous] = merge_gain(scratch, previous, best_index, layout.short);
            }
            let end = best_index + scratch.entries[best_index].count;
            scratch.entries[end - 1].start = scratch.entries[best_index].start;
            if end < max_sfb {
                scratch.gains[best_index] = merge_gain(scratch, best_index, end, layout.short);
            }
        }
        // Compact this group's sections and restore absolute band indices.
        index = 0;
        while index < max_sfb {
            let mut section = scratch.entries[index];
            let side = section_side_bits(section.count, layout.short);
            if section.codebook >= 13 {
                section.bits = 0;
            } else {
                section.codebook = best_book(&scratch.costs[index]).1;
                plan.huffman_bits += section.bits - side;
            }
            section.start = index + base;
            plan.side_bits += side;
            plan.entries[plan.count] = section;
            plan.count += 1;
            index += section.count;
        }
    }
    if let Some(section) = plan.sections().iter().find(|s| s.codebook != 0) {
        plan.first_scalefactor_band = section.start;
    }
    Ok(true)
}

pub fn write_section_data(sink: &mut impl BitSink, plan: &SectionPlan) -> Result<(), SectionError> {
    let (escape, width) = if plan.short { (7, 3) } else { (31, 5) };
    for section in plan.sections() {
        sink.write(u32::from(section.codebook), 4)?;
        let mut count = section.count;
        while count >= escape {
            sink.write(escape as u32, width)?;
            count -= escape;
        }
        sink.write(count as u32, width)?;
    }
    Ok(())
}

#[test]
fn budget_only_rejects_sections_that_cannot_fit() {
    let offsets = [0, 4, 12, 16, 20, 28, 32];
    let layout = BandLayout {
        offsets: &offsets,
        bands_per_group: 3,
        max_sfb_per_group: 3,
        short: true,
    };
    let mut scratch = SectionScratch::new();
    let mut plan = SectionPlan::new();
    let mut candidate = SectionPlan::new();
    for level in [1, 2, 4, 7, 12, 16, 8191] {
        let spectrum: [i16; 32] = core::array::from_fn(|i| if i % 3 == 0 { 0 } else { level });
        select_sections(&spectrum, layout, None, &mut plan, &mut scratch).unwrap();
        let size = plan.huffman_bits + plan.side_bits;
        assert!(!select_with_budget(&spectrum, layout, None, &mut candidate, &mut scratch, 0).unwrap());
        assert!(select_with_budget(&spectrum, layout, None, &mut candidate, &mut scratch, size).unwrap());
        assert_eq!(candidate.sections(), plan.sections());
        assert_eq!(candidate.huffman_bits + candidate.side_bits, size);
    }
}
