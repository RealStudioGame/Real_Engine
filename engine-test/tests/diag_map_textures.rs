// Temporary diagnostic: for each shipped map, report how the surface triangles are
// distributed over material slots, and whether the slot got real art or the checker.
use std::collections::BTreeMap;
use std::path::PathBuf;

#[test]
fn diagnose_map_surface_materials() {
    let dist = PathBuf::from(r"C:\dev\Real_Engine\Real_Engine V0.1.0\dist");
    std::env::set_current_dir(&dist).expect("cd dist");
    let games = [PathBuf::from(r"C:\dev\Real_Engine\Real_Engine V0.1.0\dist\real_engine")];

    for name in [
        "gm_construct",
        "test_hardware",
        "school58_test",
        "c_base",
        "sp1_intromap3",
        "test_lab",
    ] {
        let (map, source) = engine_test::physics::mapfile::load(name);
        let mut per_slot: BTreeMap<u16, usize> = BTreeMap::new();
        for vertex in &map.surfaces {
            *per_slot.entry(vertex.material).or_default() += 1;
        }
        let maps = engine_test::render::texture::all_for_map_in(&map.material_names, &games);
        let missing = engine_test::render::texture::MaterialMaps::missing();
        let mut art = 0;
        let mut checker = 0;
        println!(
            "=== {name} ({}): {} verts, {} slots used, {} names ===",
            source.describe(),
            map.surfaces.len(),
            per_slot.len(),
            map.material_names.len()
        );
        for (slot, verts) in &per_slot {
            let label = map
                .material_names
                .get(*slot as usize)
                .map(String::as_str)
                .unwrap_or("<out of range>");
            let has_art = maps
                .get(*slot as usize)
                .map(|m| m != &missing)
                .unwrap_or(false);
            if has_art {
                art += verts;
            } else {
                checker += verts;
            }
            println!(
                "  slot {slot:>3} verts {verts:>8} {} {label}",
                if has_art { "ART    " } else { "CHECKER" }
            );
        }
        println!("  -> art verts {art}, checker verts {checker}");
    }
}
