// Temporary diagnostic: trace the VMT -> basetexture -> VTF chain for the
// materials of the maps the game ships.
use std::path::{Path, PathBuf};

fn trace(root: &Path, name: &str) {
    let vmt_path = root.join("materials").join(format!("{name}.vmt"));
    let vmt = match engine_test::render::vmt::read(&vmt_path) {
        Ok(vmt) => vmt,
        Err(error) => {
            println!("{name}: vmt FAILED: {error}");
            return;
        }
    };
    let Some(base) = vmt.basetexture() else {
        println!("{name}: no $basetexture");
        return;
    };
    let vtf_path = root.join("materials").join(format!("{base}.vtf"));
    let bytes = match std::fs::read(&vtf_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            println!("{name}: basetexture '{base}' cannot be read: {error}");
            return;
        }
    };
    match engine_test::render::vtf::read(&bytes) {
        Ok(image) => println!("{name}: ok {}x{} from {base}", image.width, image.height),
        Err(error) => println!("{name}: basetexture '{base}' cannot be decoded: {error}"),
    }
}

#[test]
fn diagnose_material_chain() {
    let root = PathBuf::from(r"C:\dev\Real_Engine\Real_Engine V0.1.0\dist\real_engine");
    let cases = [
        "school58/brick",
        "school58/concrete",
        "school58/floor",
        "school58/sign",
        "GM_CONSTRUCT/CONSTRUCT_CONCRETE_FLOOR",
        "GM_CONSTRUCT/CONSTRUCT_CONCRETE_GROUND",
        "GM_CONSTRUCT/CONSTRUCT_CREDITS",
        "GM_CONSTRUCT/COLOR_ROOM",
        "gm_construct/overlay_1",
        "gm_construct/water_13_beneath",
        "GM_CONSTRUCT/WALL_TOP",
        "DEV/GRAYGRID",
        "dev/bluegrid",
    ];
    for name in cases {
        trace(&root, name);
    }
}
