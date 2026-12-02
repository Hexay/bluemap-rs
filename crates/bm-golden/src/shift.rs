//! Move a webroot map's terrain up or down in place, to view a world far below 0 or above 1000 without
//! rendering one (BlueMap#805, docs/26).

use anyhow::{Context, Result, ensure};
use bm_format::lowres::LowresTile;

use crate::WebrootMap;

pub struct Shifted {
    pub hires: usize,
    pub lowres: usize,
}

/// Adds `dy` to every hires vertex y and every written lowres height of `map`.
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

    let size = map.settings.lowres.tile_size.map(|s| s as usize);
    let mut lowres = 0;
    for lod in 1..=map.settings.lowres.lod_count {
        for t in map.tiles(lod)? {
            let mut tile = LowresTile::decode_png(&map.tile_bytes(lod, t)?, size)?;
            for z in 0..=size[1] {
                for x in 0..=size[0] {
                    if tile.meta(x, z) >> 24 == 0 {
                        continue;
                    }
                    let h = tile.height(x, z) + dy;
                    ensure!(i16::try_from(h).is_ok(), "lod {lod} {t:?}: height {h} does not fit 16 bits");
                    tile.set(x, z, tile.color(x, z), h, tile.block_light(x, z));
                }
            }
            tile.encode_png(&mut out).with_context(|| format!("lod {lod} {t:?}"))?;
            map.write_tile(lod, t, &out)?;
            lowres += 1;
        }
    }
    Ok(Shifted { hires, lowres })
}
