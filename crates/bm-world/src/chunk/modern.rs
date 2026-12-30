//! 1.18+ chunks (DataVersion ≥ 2844, BlueMap's `Chunk_1_18`): flat root, `sections[].block_states` and per-section
//! biomes, padded index arrays. 26.4+ (≥ 5116, `Chunk_26_4`): `Status` → `status`, biomes per block, not per 4³ cell.
//!
//! Retrogen: 26.4 saves complete older chunks it only loaded as neighbours with `status: noise_biomes` and
//! `retrogen.target_status: full` until something loads them fully. Blocks and heightmaps stay, `biomes` is a
//! placeholder for the per-cell `noise_biomes`, and light stays on vanilla (`isLightOn`) but is stripped by Paper.
//! BlueMap deletes their tiles (#932); we render them.

use bm_nbt::{BeArray, Compound, List, Tag};

use super::sections::{RawLight, RawSection, build_from};
use super::{BlockEntity, Chunk, ChunkContext};
use crate::Result;
use crate::packed::{Padded, ceil_log2};
use crate::registry::StateId;

pub const MIN_DATA_VERSION: i32 = 2844;
pub const V26_4: i32 = 5116;

pub fn parse(root: Compound, data_version: i32, ctx: &ChunkContext) -> Result<Chunk> {
    let v26_4 = data_version >= V26_4;
    // BlueMap reads exactly one spelling per version: a 26.4 chunk with `Status` counts as ungenerated
    let status_key: &[u8] = if v26_4 { b"status" } else { b"Status" };
    let (mut status, mut inhabited_time) = ("minecraft:empty", 0);
    let (mut heightmaps, mut sections, mut block_entities) = (None, None, None);
    let (mut retrogen_target, mut light_on) = (None, false);
    for (name, tag) in root.entries() {
        match name {
            n if n == status_key => status = tag.as_str().unwrap_or(status),
            b"InhabitedTime" => inhabited_time = tag.as_i64().unwrap_or(0),
            b"Heightmaps" => heightmaps = tag.as_compound(),
            b"sections" => sections = tag.as_list(),
            b"block_entities" => block_entities = tag.as_list(),
            b"retrogen" if v26_4 => retrogen_target = tag.as_compound().and_then(|c| c.str("target_status")),
            b"isLightOn" => light_on = tag.as_i64().is_some_and(|v| v != 0),
            _ => {}
        }
    }
    let status = status.strip_prefix("minecraft:").unwrap_or(status);
    let retrogen = status != "full" && matches!(retrogen_target, Some("minecraft:full" | "full"));
    let dim = ctx.dimension;
    let heightmap = |key: &str| {
        let data = heightmaps?.get(key)?.as_long_array()?;
        let packed = Padded::new(ceil_log2(dim.height as usize + 1) as u8);
        packed
            .holds(data.len(), 256)
            .then(|| Box::new(std::array::from_fn(|i| (packed.get_with(|l| data.get(l), i) as i32 + dim.min_y) as i16)))
    };
    let has_light = status == "full" || (retrogen && light_on);
    let sections = build_from(sections, |c| raw_section(c, v26_4, retrogen), ctx);
    Ok(Chunk {
        data_version,
        generated: status != "empty" || retrogen,
        has_light,
        retrogen,
        inhabited_time,
        min_section: sections.min,
        sections: sections.sections,
        arrays: sections.arrays,
        legacy_biomes: None,
        sky_default: if dim.has_skylight { 15 } else { 0 },
        unlit_surface: if retrogen && !has_light { heightmap("MOTION_BLOCKING_NO_LEAVES") } else { None },
        world_surface: heightmap("WORLD_SURFACE"),
        ocean_floor: heightmap("OCEAN_FLOOR"),
        block_entities: block_entities.map(parse_block_entities).unwrap_or_default(),
    })
}

fn raw_section(c: Compound, v26_4: bool, retrogen: bool) -> Option<RawSection> {
    let (mut y, mut block_states, mut block_light, mut sky_light) = (None, None, None, None);
    let (mut biomes, mut noise_biomes) = (None, None);
    for (name, tag) in c.entries() {
        match name {
            b"Y" => y = tag.as_i64(),
            b"block_states" => block_states = tag.as_compound(),
            b"biomes" => biomes = tag.as_compound(),
            b"noise_biomes" if retrogen => noise_biomes = tag.as_compound(),
            b"BlockLight" => block_light = tag.as_byte_array().and_then(RawLight::from_nibbles),
            b"SkyLight" => sky_light = tag.as_byte_array().and_then(RawLight::from_nibbles),
            _ => {}
        }
    }
    let (palette, data) = palette_and_data(block_states);
    let (biome_palette, biome_data) = palette_and_data(noise_biomes.or(biomes));
    Some(RawSection {
        y: y? as i32,
        palette,
        data,
        spanning: false,
        biome_palette,
        biome_data,
        biomes_per_block: v26_4 && noise_biomes.is_none(),
        block_light,
        sky_light,
    })
}

/// `palette` and `data` of a paletted container.
fn palette_and_data(c: Option<Compound>) -> (Option<List>, Option<BeArray<8>>) {
    let (mut palette, mut data) = (None, None);
    for (name, tag) in c.iter().flat_map(|c| c.entries()) {
        match name {
            b"palette" => palette = tag.as_list(),
            b"data" => data = tag.as_long_array(),
            _ => {}
        }
    }
    (palette, data)
}

/// A palette entry: `{Name, Properties}` (≤ 26.2), `{id, properties}` (26.3+), or a bare name / `{"": name}`
/// meaning the block's default state. Anything malformed is `MISSING` rather than failing the chunk.
pub(super) fn palette_state(tag: Tag, ctx: &ChunkContext) -> StateId {
    match ctx.palette {
        Some(cache) => cache.get_or(tag, || resolve_state(tag, ctx)),
        None => resolve_state(tag, ctx),
    }
}

fn resolve_state(tag: Tag, ctx: &ChunkContext) -> StateId {
    let c = match tag {
        Tag::String(_) => return tag.as_str().map_or(StateId::MISSING, |n| ctx.states.default_state(n)),
        Tag::Compound(c) => c,
        _ => return StateId::MISSING,
    };
    let (mut name, mut bare, mut props) = (None, None, None);
    for (key, value) in c.entries() {
        match key {
            b"Name" | b"id" => name = value.as_str(),
            b"" => bare = value.as_str(),
            b"Properties" | b"properties" => props = value.as_compound(),
            _ => {}
        }
    }
    match (name.or(bare), props) {
        (None, _) => StateId::MISSING,
        (Some(n), None) if bare.is_some() => ctx.states.default_state(n),
        (Some(n), props) => {
            let mut pairs: Vec<(&str, &str)> = props
                .into_iter()
                .flat_map(|p| p.entries())
                .filter_map(|(k, v)| Some((std::str::from_utf8(k).ok()?, v.as_str()?)))
                .collect();
            ctx.states.intern(n, &mut pairs)
        }
    }
}

pub(super) fn parse_block_entities(list: List) -> Vec<BlockEntity> {
    list.compounds()
        .filter_map(|c| {
            let (mut id, mut x, mut y, mut z) = (None, None, None, None);
            for (key, value) in c.entries() {
                match key {
                    b"id" => id = value.as_str(),
                    b"x" => x = value.as_i64(),
                    b"y" => y = value.as_i64(),
                    b"z" => z = value.as_i64(),
                    _ => {}
                }
            }
            Some(BlockEntity { id: id?.into(), x: x? as i32, y: y? as i32, z: z? as i32 })
        })
        .collect()
}
