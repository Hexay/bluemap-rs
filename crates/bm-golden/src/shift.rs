//! Move a webroot map's terrain up or down in place, to view a world far below 0 or above 1000 without
//! rendering one (BlueMap#805, docs/26).

use anyhow::{Context, Result, ensure};
use bm_format::lowres::LowresTile;
use bm_map::lowres::{LowresTileManager, MemoryStore};

use crate::WebrootMap;

pub struct Shifted {
    pub hires: usize,
    pub lowres: usize,
}

/// Adds `dy` to every hires vertex y and every coloured LOD-1 lowres height of `map`; coarser LODs are rebuilt.
pub fn shift_y(map: &WebrootMap, dy: i32) -> Result<Shifted> {
    let mut out = Vec::new();
    let mut hires = 0;
    for t in map.tiles(0)? {
        let mut model = crate::roundtrip::to_model(&crate::parse(&map.tile_bytes(0, t)?)?);
        model.position.iter_mut().skip(1).step_by(3).for_each(|y| *y += dy as f32);
        model.write_prbm(&mut out)?;
        map.write_tile(0, t, &out)?;
        hires += 1;
    }

    // coarser LODs are rebuilt from the shifted LOD 1 as a render would, so their edges average in empty columns
    let lowres_settings = &map.settings.lowres;
    let size = lowres_settings.tile_size;
    let size_px = size.map(|s| s as usize);
    let mut layers =
        LowresTileManager::new(MemoryStore::default(), size, lowres_settings.lod_count, lowres_settings.lod_factor);
    for t in map.tiles(1)? {
        let tile = LowresTile::decode_png(&map.tile_bytes(1, t)?, size_px)?;
        for z in 0..size_px[1] {
            for x in 0..size_px[0] {
                if tile.meta(x, z) >> 24 == 0 {
                    continue;
                }
                // a column with no colour holds the renderer's placeholder 0, which no world offset moves
                let h = if tile.color(x, z) >> 24 == 0 { tile.height(x, z) } else { tile.height(x, z) + dy };
                ensure!(i16::try_from(h).is_ok(), "lod 1 {t:?}: height {h} does not fit 16 bits");
                let (wx, wz) = (t.0 * size[0] + x as i32, t.1 * size[1] + z as i32);
                layers.set_argb(wx, wz, tile.color(x, z), h, i32::from(tile.block_light(x, z)))?;
            }
        }
    }
    layers.flush()?;
    let mut lowres = 0;
    for lod in 1..=lowres_settings.lod_count {
        let existing = map.tiles(lod)?;
        for (&(l, t), tile) in &layers.store().tiles {
            if l != lod {
                continue;
            }
            ensure!(existing.contains(&t), "lod {lod} {t:?}: rebuilt a tile the map does not have");
            tile.encode_png(&mut out).with_context(|| format!("lod {lod} {t:?}"))?;
            map.write_tile(lod, t, &out)?;
            lowres += 1;
        }
    }
    Ok(Shifted { hires, lowres })
}
