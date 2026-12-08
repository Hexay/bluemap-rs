//! Chunk biomes: 1.13–1.17 chunk-wide arrays, 1.18–26.3 per-section 4×4×4 cells, 26.4+ one id per block.

use bm_nbt::Tag;

use super::sections::{RawSection, Span};
use super::{Chunk, ChunkContext, block_index, column_index};
use crate::packed::{Padded, ceil_log2};
use crate::registry::BiomeId;

pub(super) enum SectionBiomes {
    Single(BiomeId),
    /// 4×4×4 cells, index `(y/4)*16 + (z/4)*4 + x/4`.
    Cells(u32),
    /// 26.4+ (BlueMap's `Chunk_26_4`): one id per block, indexed like block states.
    Blocks {
        palette: Span,
        words: Span,
        indices: Padded,
    },
}

pub(super) enum LegacyBiomes {
    /// 1.13–1.14: one id per block column, index `z*16 + x`.
    Columns(Box<[BiomeId; 256]>),
    /// 1.15–1.17 as BlueMap reads them: 64 cells repeated every 16 blocks of height.
    Cells(Box<[BiomeId; 64]>),
}

/// Where sections' biomes go while a chunk's [`super::sections::Arrays`] are filled.
pub(super) struct BiomeSink<'a> {
    pub cells: &'a mut Vec<[BiomeId; 64]>,
    pub palettes: &'a mut Vec<BiomeId>,
    pub words: &'a mut Vec<u64>,
}

impl Chunk {
    pub fn biome(&self, x: i32, y: i32, z: i32) -> BiomeId {
        let cell = ((y & 12) << 2 | z & 12 | (x & 12) >> 2) as usize;
        match &self.legacy_biomes {
            Some(LegacyBiomes::Columns(ids)) => return ids[column_index(x, z)],
            Some(LegacyBiomes::Cells(cells)) => return cells[cell],
            None => {}
        }
        self.section(y).map_or(BiomeId::DEFAULT, |s| match s.biomes {
            SectionBiomes::Single(b) => b,
            SectionBiomes::Cells(k) => self.arrays.biomes[k as usize][cell],
            SectionBiomes::Blocks { palette, words, indices } => {
                let id = indices.get(words.of(&self.arrays.words), block_index(x, y, z));
                palette.of(&self.arrays.biome_palettes).get(id as usize).copied().unwrap_or(BiomeId::DEFAULT)
            }
        })
    }

    /// Whether [`Chunk::biome`] is constant over every aligned 4×4×4 cell: false for 1.13–1.14's per-column ids and
    /// for 26.4+ chunks with a section of per-block ids.
    pub fn biome_cells(&self) -> bool {
        match self.legacy_biomes {
            Some(LegacyBiomes::Columns(_)) => false,
            Some(LegacyBiomes::Cells(_)) => true,
            None => !self.sections.iter().flatten().any(|s| matches!(s.biomes, SectionBiomes::Blocks { .. })),
        }
    }
}

impl RawSection<'_> {
    /// Cell arrays this section's biomes take.
    pub(super) fn biome_cells(&self) -> usize {
        usize::from(!self.biomes_per_block && self.has_biome_data())
    }

    /// Palette entries and longs its per-block biomes take.
    pub(super) fn biome_block_sizes(&self) -> (usize, usize) {
        match (self.biome_palette, self.biome_data) {
            (Some(p), Some(d)) if self.biomes_per_block && p.len() >= 2 => (p.len(), d.len()),
            _ => (0, 0),
        }
    }

    fn has_biome_data(&self) -> bool {
        self.biome_palette.is_some_and(|l| l.len() >= 2) && self.biome_data.is_some()
    }
}

pub(super) fn section_biomes(r: &RawSection, ctx: &ChunkContext, sink: &mut BiomeSink) -> SectionBiomes {
    let Some(list) = r.biome_palette else { return SectionBiomes::Single(BiomeId::DEFAULT) };
    let resolve = |t: Tag| t.as_str().map_or(BiomeId::DEFAULT, |n| ctx.biomes.intern(n));
    if r.biomes_per_block {
        return block_biomes(r, list.iter().map(resolve), sink);
    }
    let mut small = [BiomeId::DEFAULT; 64];
    let big: Vec<BiomeId>;
    // 64 cells index at most 64 entries of a valid palette; only corrupt ones are longer
    let palette: &[BiomeId] = if list.len() <= 64 {
        let mut n = 0;
        for t in list.iter() {
            small[n] = resolve(t);
            n += 1;
        }
        &small[..n]
    } else {
        big = list.iter().map(resolve).collect();
        &big
    };
    match (palette.len(), r.biome_data) {
        (0, _) => SectionBiomes::Single(BiomeId::DEFAULT),
        (1, _) | (_, None) => SectionBiomes::Single(palette[0]),
        (n, Some(data)) => {
            let indices = Padded::new(ceil_log2(n).max(1) as u8);
            sink.cells.push(std::array::from_fn(|i| {
                palette.get(indices.get_with(|l| data.get(l), i) as usize).copied().unwrap_or(BiomeId::DEFAULT)
            }));
            SectionBiomes::Cells(sink.cells.len() as u32 - 1)
        }
    }
}

fn block_biomes(r: &RawSection, palette: impl Iterator<Item = BiomeId>, sink: &mut BiomeSink) -> SectionBiomes {
    let start = sink.palettes.len();
    sink.palettes.extend(palette);
    let span = Span::since(start, sink.palettes);
    match (span.len(), r.biome_data) {
        (0, _) => SectionBiomes::Single(BiomeId::DEFAULT),
        (1, _) | (_, None) => {
            let first = sink.palettes[start];
            sink.palettes.truncate(start);
            SectionBiomes::Single(first)
        }
        (n, Some(data)) => {
            let at = sink.words.len();
            sink.words.extend(data.iter());
            let indices = Padded::new(ceil_log2(n).max(1) as u8);
            SectionBiomes::Blocks { palette: span, words: Span::since(at, sink.words), indices }
        }
    }
}
