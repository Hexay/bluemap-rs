//! 26.4 chunks (BlueMap 5.30's `Chunk_26_4`, DataVersion ≥ 5116): `status` rename and per-block biomes.

use bm_nbt::Writer;

use super::*;

const BIOMES: [&str; 5] = ["plains", "desert", "swamp", "taiga", "jungle"];

/// One section at y=0 of stone; biomes from `palette` with per-block `indices` packed at `bits`.
fn chunk(data_version: i32, status_key: &str, palette: &[&str], indices: Option<(&[u32], u32)>) -> Vec<u8> {
    let mut w = Writer::new();
    w.int("DataVersion", data_version).string(status_key, "minecraft:full");
    w.begin_compound_list("sections", 1).byte("Y", 0);
    w.begin_compound("block_states").string_list("palette", &["stone"]).end_compound();
    w.begin_compound("biomes").string_list("palette", palette);
    if let Some((values, bits)) = indices {
        w.long_array("data", &pack(values, bits));
    }
    w.end_compound();
    w.byte_array("SkyLight", &[0xFF; 2048]).end_compound();
    w.finish()
}

fn name(f: &Fixture, b: BiomeId) -> String {
    f.biomes.name(b).to_string()
}

/// `linearIndex16(x, y, z) % 5`: neighbours inside one 4×4×4 cell differ.
fn per_block() -> Vec<u32> {
    (0..4096).map(|i| i % 5).collect()
}

#[test]
fn status_is_lower_case_from_26_4() {
    let f = Fixture::new();
    let c = f.parse(&chunk(modern::V26_4, "status", &["plains"], None)).unwrap();
    assert!(c.generated && c.has_light);
    let c = f.parse(&chunk(modern::V26_4, "Status", &["plains"], None)).unwrap();
    assert!(!c.generated && !c.has_light, "26.4 ignores `Status`");
    let c = f.parse(&chunk(modern::V26_4 - 1, "status", &["plains"], None)).unwrap();
    assert!(!c.generated, "before 26.4 only `Status` is read");
    let c = f.parse(&chunk(modern::V26_4 - 1, "Status", &["plains"], None)).unwrap();
    assert!(c.generated && c.has_light);
}

#[test]
fn biomes_are_per_block_from_26_4() {
    let f = Fixture::new();
    let values = per_block();
    // 5 entries: 3 bits, 21 per long, top bit of each long unused
    let c = f.parse(&chunk(modern::V26_4, "status", &BIOMES, Some((&values, 3)))).unwrap();
    assert!(!c.biome_cells());
    for (x, y, z) in [(0, 0, 0), (1, 0, 0), (2, 3, 1), (15, 15, 15), (-1, 7, 20), (7, 9, 4)] {
        let i = ((y & 15) << 8 | (z & 15) << 4 | x & 15) as usize;
        assert_eq!(name(&f, c.biome(x, y, z)), format!("minecraft:{}", BIOMES[i % 5]), "{x} {y} {z}");
    }
    assert_eq!(c.biome(0, 16, 0), BiomeId::DEFAULT, "no section");
    assert_eq!(c.block(1, 0, 0), f.states.intern("stone", &mut []));
}

#[test]
fn the_same_data_before_26_4_reads_as_cells() {
    let f = Fixture::new();
    let values = per_block();
    let c = f.parse(&chunk(modern::V26_4 - 1, "Status", &BIOMES, Some((&values, 3)))).unwrap();
    assert!(c.biome_cells());
    // linearIndex4: x/4 picks the cell, so x = 0..3 share index 0
    assert_eq!(name(&f, c.biome(1, 0, 0)), "minecraft:plains");
    assert_eq!(name(&f, c.biome(4, 0, 0)), "minecraft:desert");
}

/// An old chunk 26.4 saved half-upgraded: placeholder `biomes`, the real cells in `noise_biomes`.
fn retrogen_chunk(target: &str, light_on: bool) -> Vec<u8> {
    let cells: Vec<u32> = (0..64).map(|i| i % 5).collect();
    let mut w = Writer::new();
    w.int("DataVersion", modern::V26_4).string("status", "minecraft:noise_biomes");
    w.begin_compound("retrogen").string("target_status", target).end_compound();
    if light_on {
        w.byte("isLightOn", 1);
    }
    // 9-bit heights above y=-64
    w.begin_compound("Heightmaps").long_array("MOTION_BLOCKING_NO_LEAVES", &pack(&[64 + 12; 256], 9)).end_compound();
    w.begin_compound_list("sections", 1).byte("Y", 0);
    w.begin_compound("block_states").string_list("palette", &["stone"]).end_compound();
    w.begin_compound("biomes").string_list("palette", &["plains"]).end_compound();
    w.begin_compound("noise_biomes").string_list("palette", &BIOMES).long_array("data", &pack(&cells, 3));
    w.end_compound();
    if light_on {
        w.byte_array("SkyLight", &[0x33; 2048]).byte_array("BlockLight", &[0x77; 2048]);
    }
    w.end_compound();
    w.finish()
}

#[test]
fn retrogen_pending_chunks_keep_their_biomes_and_light() {
    let f = Fixture::new();
    let c = f.parse(&retrogen_chunk("minecraft:full", true)).unwrap();
    assert!(c.generated && c.retrogen && c.has_light);
    assert_eq!(c.light(0, 0, 0), (3, 7), "vanilla keeps the light");
    assert!(c.biome_cells());
    assert_eq!(name(&f, c.biome(3, 0, 0)), "minecraft:plains");
    assert_eq!(name(&f, c.biome(4, 0, 0)), "minecraft:desert");

    let c = f.parse(&retrogen_chunk("minecraft:full", false)).unwrap();
    assert!(c.generated && c.retrogen && !c.has_light);
    for (y, sky) in [(20, 15), (12, 15), (11, 14), (0, 3), (-3, 0), (-60, 0)] {
        assert_eq!(c.light(0, y, 0), (sky, 0), "Paper strips the light: estimated at y={y}");
    }
    let (mut states, mut light) = (Vec::new(), Vec::new());
    c.column_into(5, 9, -20, 40, &mut states, &mut light);
    let single: Vec<_> = (-20..=40).map(|y| c.light(5, y, 9)).map(|(s, b)| [s, b]).collect();
    assert_eq!((states.len(), light), (61, single));
}

#[test]
fn unfinished_chunks_waiting_for_retrogen_stay_unrendered() {
    let f = Fixture::new();
    let c = f.parse(&retrogen_chunk("minecraft:terrain", true)).unwrap();
    assert!(!c.retrogen && !c.has_light);
    assert_eq!(name(&f, c.biome(4, 0, 0)), "minecraft:plains", "read as BlueMap does");
}

#[test]
fn per_block_fallbacks_match_bluemap() {
    let f = Fixture::new();
    let mut values = per_block();
    values[1] = 7;
    let c = f.parse(&chunk(modern::V26_4, "status", &BIOMES, Some((&values, 3)))).unwrap();
    assert_eq!(c.biome(1, 0, 0), BiomeId::DEFAULT, "index past the palette");

    let c = f.parse(&chunk(modern::V26_4, "status", &BIOMES, Some((&values[..42], 3)))).unwrap();
    assert_eq!(name(&f, c.biome(2, 0, 0)), "minecraft:swamp");
    assert_eq!(name(&f, c.biome(5, 5, 5)), "minecraft:plains", "past the data reads index 0");

    let c = f.parse(&chunk(modern::V26_4, "status", &BIOMES[..2], None)).unwrap();
    assert_eq!(name(&f, c.biome(3, 3, 3)), "minecraft:plains", "no data");
    assert!(c.biome_cells(), "uniform sections keep the 4³ fast path");

    let c = f.parse(&chunk(modern::V26_4, "status", &["swamp"], Some((&values, 3)))).unwrap();
    assert_eq!(name(&f, c.biome(1, 0, 0)), "minecraft:swamp", "single entry ignores data");
    let c = f.parse(&chunk(modern::V26_4, "status", &[], None)).unwrap();
    assert_eq!(c.biome(0, 0, 0), BiomeId::DEFAULT, "empty palette");
}
