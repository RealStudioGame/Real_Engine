//! Checks over the shipped maps, so a broken one is caught by `cargo test` rather
//! than by someone walking into a wall.
//!
//! A map is content, and content has no compiler to complain for it. These tests are
//! that compiler: they parse what is on disk and assert the properties the map is
//! supposed to have, which is the only thing that keeps a hand-written `.map` and
//! the physics code honest about each other.

use engine::physics::brush::Brush;
use engine::physics::map::{self, MapData};
use engine::physics::mapfile;
use engine::physics::trace::{CONTENTS_SOLID, CONTENTS_TRIGGER, CONTENTS_WATER};
use engine::physics::CollisionWorld;

const LAB: &str = "test_lab";

/// The repository root, found from this package's manifest directory.
///
/// Not the current directory: Cargo runs a test with the *package* directory as its
/// working directory, so a test that opened `maps/…` directly worked while these files
/// lived at the repository root and broke the moment the launcher became its own
/// package. Resolving from the manifest means the test finds the maps wherever the
/// package sits.
fn repo_root() -> std::path::PathBuf {
    // The launcher is `crates/launcher`, so the root is two levels up: `launcher` is
    // the package, `crates` is only a folder, and stopping at either would look for
    // maps in a place that has none.
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the launcher package should sit two levels inside the repository")
        .to_path_buf()
}

/// The shipped maps directory.
fn maps_dir() -> std::path::PathBuf {
    let dir = repo_root().join("maps");
    assert!(
        dir.is_dir(),
        "{} should hold the shipped maps",
        dir.display()
    );
    dir
}

/// The lab, parsed from the text file.
fn lab() -> MapData {
    let path = maps_dir().join(format!("{LAB}.map"));
    let source = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    map::parse(&source).unwrap_or_else(|e| panic!("{} should parse: {e}", path.display()))
}

fn brushes_where(map: &MapData, test: impl Fn(&Brush) -> bool) -> Vec<&Brush> {
    map.brushes.iter().filter(|b| test(b)).collect()
}

fn has_contents(map: &MapData, contents: u32) -> bool {
    map.brushes.iter().any(|b| b.contents == contents)
}

#[test]
fn the_lab_parses() {
    let map = lab();
    assert!(map.brushes.len() > 40, "only {} brushes", map.brushes.len());
    assert!(map.lights.len() >= 10, "only {} lights", map.lights.len());
    assert_eq!(map.spawn.x, -1400.0, "the spawn should be at the west end");
}

#[test]
fn the_lab_loads_in_either_format() {
    // The whole point of the loader: the same map, read as text or as binary, with
    // no difference in what the player walks into.
    let (text_map, source) = mapfile::load(LAB);
    assert!(
        matches!(source, mapfile::Source::Text(_) | mapfile::Source::Binary(_)),
        "the lab should be found on disk, got {source:?}"
    );
    let expected = lab();
    assert_eq!(text_map.brushes.len(), expected.brushes.len());
    assert_eq!(text_map.lights.len(), expected.lights.len());

    // Compiling and reading the binary back has to give the same world, which is
    // the only way a `.bsp` can be trusted as a cache.
    let bytes = engine::physics::bspfile::write(&expected);
    let decoded = engine::physics::bspfile::read(&bytes).expect("the lab should read back");
    assert_eq!(decoded.brushes.len(), expected.brushes.len());
    assert_eq!(decoded.lights.len(), expected.lights.len());
    for (was, now) in expected.brushes.iter().zip(decoded.brushes.iter()) {
        assert_eq!(now.bounds.mins, was.bounds.mins);
        assert_eq!(now.bounds.maxs, was.bounds.maxs);
        assert_eq!(now.contents, was.contents);
        assert_eq!(now.entity, was.entity);
        assert_eq!(now.material, was.material);
    }
}

#[test]
fn the_lab_has_a_floor_under_the_spawn() {
    let map = lab();
    let spawn = map.spawn;
    let world = CollisionWorld::new();
    let mut world = world;
    world.set_brushes(map.brushes.clone());
    // The spawn must not be inside anything, or a player starts stuck.
    assert!(
        !world.point_solid(spawn, engine::physics::trace::Hull::player_stand()),
        "the spawn is inside geometry"
    );
    // And there has to be something to land on.
    let probe = world.trace_move(
        spawn,
        engine::math::Vec3::new(0.0, 0.0, -64.0),
        engine::physics::trace::Hull::player_stand(),
    );
    assert!(probe.hit(), "nothing under the spawn to stand on");
    assert!(
        probe.plane.normal.z >= 0.7,
        "the floor is not horizontal: {:?}",
        probe.plane.normal
    );
}

#[test]
fn the_lab_uses_every_kind_of_contents_it_can() {
    let map = lab();
    assert!(has_contents(&map, CONTENTS_SOLID), "no solid geometry at all");
    assert!(
        has_contents(&map, CONTENTS_WATER),
        "the water pool should be water, not a solid block"
    );
    assert!(
        has_contents(&map, CONTENTS_TRIGGER),
        "the trigger volume is the case that must not block"
    );
}

#[test]
fn the_lab_uses_every_material_the_palette_knows() {
    let map = lab();
    for (index, name) in map::MATERIAL_NAMES.iter().enumerate() {
        assert!(
            map.brushes.iter().any(|b| b.material == index as u16),
            "no brush uses the {name} material"
        );
    }
}

#[test]
fn the_lab_has_a_brush_entity_and_worldspawn_geometry() {
    let map = lab();
    let entities: Vec<u16> = map
        .brushes
        .iter()
        .filter_map(|b| b.entity)
        .collect();
    assert!(!entities.is_empty(), "no brush belongs to an entity");
    assert!(
        map.brushes.iter().any(|b| b.entity.is_none()),
        "nothing belongs to worldspawn"
    );
    assert!(entities.contains(&1), "the platform should be entity 1");
}

#[test]
fn the_lab_has_the_stairs_the_step_movement_needs() {
    let map = lab();
    // A riser of exactly `sv_stepsize` must be climbable, and one above it must not,
    // so both have to exist for the difference to mean anything.
    let step = 18.0f32;
    let climbable = brushes_where(&map, |b| {
        let h = b.bounds.maxs.z - b.bounds.mins.z;
        (h - step).abs() < 0.01
    });
    assert!(!climbable.is_empty(), "no step at the {step} unit limit");

    let too_tall = brushes_where(&map, |b| {
        let h = b.bounds.maxs.z - b.bounds.mins.z;
        h > step && h < 64.0
    });
    assert!(
        !too_tall.is_empty(),
        "no ledge between {step} and jump height to fail against"
    );

    let wall = brushes_where(&map, |b| b.bounds.maxs.z - b.bounds.mins.z >= 64.0);
    assert!(!wall.is_empty(), "nothing tall enough to test a jump against");
}

#[test]
fn the_lab_has_a_roof_low_enough_to_stop_a_jump() {
    // A wall only proves the wall is too tall. Whether a jump has a ceiling above it
    // is a separate case, and it is the one that catches a jump being applied when
    // the player has already hit something.
    let map = lab();
    let mut world = CollisionWorld::new();
    world.set_brushes(map.brushes.clone());

    // Stand under the low tunnel and jump: the head must hit the roof, not pass it.
    let under_the_tunnel = engine::math::Vec3::new(300.0, 330.0, 1.0);
    let mut state = engine::physics::movement::MoveState::standing(under_the_tunnel);
    state.on_ground = true;
    let cfg = engine::physics::movement::MoveConfig::default();
    let dt = 1.0 / 66.0;
    let jump = engine::core::types::UserCmd::new(
        engine::core::types::Buttons(engine::core::types::Buttons::IN_JUMP),
        0.0,
        0.0,
        0.0,
    );
    // One tick with the key down, then released. Holding it is auto-hop, and the
    // player would be in the air at the end for a reason that has nothing to do with
    // the roof.
    engine::physics::movement::player_move(&world, &mut state, &jump, dt, &cfg);
    let still = engine::core::types::UserCmd::default();
    for _ in 0..120 {
        engine::physics::movement::player_move(&world, &mut state, &still, dt, &cfg);
    }
    assert!(
        state.origin.z < 30.0,
        "jumped clean through a 48 unit roof to z={}",
        state.origin.z
    );
    assert!(state.on_ground, "should be back on the floor afterwards");
}

#[test]
fn the_lab_has_a_low_tunnel_that_needs_ducking() {
    let map = lab();
    // A standing hull is 72 units. Anything spanning a walking route at less than
    // that is the case where ducking has to work.
    let low = brushes_where(&map, |b| {
        let height = b.bounds.maxs.z - b.bounds.mins.z;
        height > 24.0 && height < 72.0 && b.contents == CONTENTS_SOLID
    });
    assert!(
        !low.is_empty(),
        "no low ceiling: ducking is never exercised"
    );
}

#[test]
fn the_lab_has_a_dark_room_with_a_short_radius_lamp() {
    let map = lab();
    // Light falloff needs a range of radii to be visible; a map where every lamp
    // reaches the whole room cannot show it.
    let radii: Vec<f32> = map.lights.iter().map(|l| l.radius).collect();
    let shortest = radii.iter().cloned().fold(f32::MAX, f32::min);
    let longest = radii.iter().cloned().fold(0.0, f32::max);
    assert!(
        shortest < longest / 2.0,
        "every lamp is the same size: {shortest} to {longest}"
    );
    // And at least one saturated colour, so per-light colour is visible.
    let coloured = map
        .lights
        .iter()
        .any(|l| l.color.x != l.color.y || l.color.y != l.color.z);
    assert!(coloured, "every lamp is white, so colour cannot be seen");
}

#[test]
fn the_lab_builds_a_collision_tree_without_blowing_up() {
    let map = lab();
    let mut world = CollisionWorld::new();
    world.set_brushes(map.brushes.clone());
    assert!(world.uses_bsp(), "the tree should be in use");
    assert!(
        world.bsp().node_count() > 1,
        "a world this size should be more than one node"
    );
    // The spawn has to be traceable in the real world, not just in the brush list.
    let probe = world.trace_move(
        map.spawn,
        engine::math::Vec3::new(0.0, 0.0, -64.0),
        engine::physics::trace::Hull::player_stand(),
    );
    assert!(probe.hit(), "the tree does not see the floor under the spawn");
}

#[test]
fn the_lab_and_the_hall_map_are_both_shipped() {
    // The hall map is what the network test hosts, so a rename would break the
    // multiplayer test in a way nothing else would notice.
    let (hall, source) = mapfile::load("test_hall");
    assert!(
        matches!(source, mapfile::Source::Text(_) | mapfile::Source::Binary(_)),
        "test_hall should be on disk, got {source:?}"
    );
    assert!(!hall.brushes.is_empty());
}

/// The Valve-format laboratory, which is what a real Source map looks like.
const LAB_VMF: &str = "test_lab_vmf";

#[test]
fn the_vmf_laboratory_parses_into_the_same_shape_as_the_text_one() {
let path = maps_dir().join(format!("{LAB_VMF}.vmf"));
    let source = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} should be readable: {e}", path.display()));
    let file = engine::physics::vmf::parse(&source)
        .unwrap_or_else(|e| panic!("{} should parse: {e}", path.display()));
    let (brushes, lights, spawn) = engine::physics::vmf::to_map_data(&file);

// 64 world brushes: the 55 the map had before the palette grew, plus a tile of each of
    // the nine materials added since. The platform is deliberately not in this count: a
    // moving entity is published as a dynamic collider every tick, and a static copy
    // would leave a platform standing where the map put it.
    assert_eq!(brushes.len(), 64, "every world box should have become a brush");
    assert_eq!(lights.len(), 11, "each light entity should be a lamp");
    assert_eq!(spawn, engine::math::Vec3::new(-1400.0, -750.0, 1.0));

    // The entity tree is kept, not flattened away: this is the difference between
    // reading a Source map and reading a list of boxes.
    let kinds: Vec<engine::physics::vmf::EntityKind> =
        file.entities.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds.iter()
            .filter(|k| **k == engine::physics::vmf::EntityKind::Light)
            .count(),
        11
    );
    assert!(kinds.contains(&engine::physics::vmf::EntityKind::World));
    assert!(kinds.contains(&engine::physics::vmf::EntityKind::Spawn));
    assert!(kinds.contains(&engine::physics::vmf::EntityKind::Movable));

    // The platform keeps its keys, so an entity system can move it later.
    let plat = file
        .entities
        .iter()
        .find(|e| e.classname == "func_plat")
        .expect("the map should have a platform");
assert_eq!(plat.keys.get("movedir").map(String::as_str), Some("$up"));
    assert_eq!(plat.origin.x, 1375.0);

    // And the platform is reachable through the entity system rather than through the
    // static tree, so this is the only place its geometry has to be correct.
    let entities = engine::entity::Entities::from_file(&file);
    let platform = entities
        .iter()
        .find(|e| e.classname == "func_plat")
        .expect("the entity system should have built the platform");
    assert_eq!(platform.kind, engine::physics::vmf::EntityKind::Movable);
    let seated = platform.bounds();
    assert!(
        seated.mins.x >= 1300.0 && seated.mins.x <= 1400.0,
        "the platform should sit at the origin the map gave it, {seated:?}"
    );
    assert!(
        entities.colliders().iter().any(|(_, bounds, _)| {
            (bounds.mins.x - seated.mins.x).abs() < 1.0
        }),
        "the platform should be solid from the first frame"
    );
}

#[test]
fn the_vmf_laboratory_is_walkable() {
    // A file that parses is not enough: the spawn has to be clear and there has to
    // be a floor under it, or the map loads and traps the player.
    let path = maps_dir().join(format!("{LAB_VMF}.vmf"));
    let source = std::fs::read_to_string(&path).expect("the vmf map is shipped");
    let file = engine::physics::vmf::parse(&source).expect("and parses");
    let (brushes, _, spawn) = engine::physics::vmf::to_map_data(&file);

    let mut world = CollisionWorld::new();
    world.set_brushes(brushes);
    assert!(
        !world.point_solid(spawn, engine::physics::trace::Hull::player_stand()),
        "the spawn is inside geometry"
    );
    let probe = world.trace_move(
        spawn,
        engine::math::Vec3::new(0.0, 0.0, -64.0),
        engine::physics::trace::Hull::player_stand(),
    );
    assert!(probe.hit(), "nothing under the spawn to stand on");
    assert!(
        probe.plane.normal.z >= 0.7,
        "the floor is not horizontal: {:?}",
        probe.plane.normal
    );
    assert!(world.uses_bsp(), "the tree should be in use");
}

#[test]
fn the_vmf_laboratory_loads_through_the_shared_loader() {
    // The same promise as every other map: it loads by name, in whichever format is
    // newest, and the launcher and the server agree on the result.
    let (loaded, source) = engine::physics::mapfile::load(LAB_VMF);
    assert!(
        matches!(
            source,
            engine::physics::mapfile::Source::Vmf(_)
                | engine::physics::mapfile::Source::Binary(_)
        ),
        "the vmf map should be found on disk, got {source:?}"
    );
    // One brush per box in the map, which now includes a tile of every material in the
    // palette rather than only the first nine.
    assert_eq!(loaded.brushes.len(), 64);
    assert_eq!(loaded.lights.len(), 11);
}

#[test]
fn the_vmf_laboratory_uses_real_materials_and_not_the_debug_one() {
    // A map where every surface came out as the debug material still loads and
    // still has the right brush count, so it has to be checked here: a texture
    // path like `concrete/floor001` looks exactly like a key to anything testing
    // words by shape, and the map then renders in the debug colour everywhere.
    let path = maps_dir().join(format!("{LAB_VMF}.vmf"));
    let source = std::fs::read_to_string(&path).expect("the vmf map is shipped");
    let file = engine::physics::vmf::parse(&source).expect("and parses");
    let (brushes, _, _) = engine::physics::vmf::to_map_data(&file);

    let named = |name: &str| engine::physics::map::material_index(name).unwrap();
    let count = |material: u16| brushes.iter().filter(|b| b.material == material).count();
    // Nothing should come out as the debug material, and that includes the two brushes
    // that used to be the exception: the tile named after a texture this engine has never
    // heard of, and the trigger volume, whose texture path has no palette word in it.
    // Both are now concrete. A real map names dozens of textures no palette has, and
    // painting them magenta made a whole level look broken rather than one surface.
    assert_eq!(
        count(named("debug")),
        0,
        "an unknown texture should fall back to concrete, not to the debug material"
    );
    // And the fallback itself, checked where it happens: the tile is named after a
    // texture no palette has heard of, so it has to come out as concrete.
    assert_eq!(
        engine::physics::vmf::material_for("ts_unheard_of001"),
        named("concrete"),
        "a name with no palette word in it is concrete"
    );
    assert_eq!(
        engine::physics::vmf::material_for("metal/floorMetal001"),
        named("metal"),
        "a known name still finds its own material"
    );
    assert!(count(named("concrete")) > 20, "the floor and stairs are concrete");
    assert!(count(named("brick")) >= 3, "the walls are brick");
    assert!(count(named("plaster")) >= 2, "the ceiling and a pad are plaster");
    assert_eq!(count(named("water")), 2, "the pool and its tile are water");
    assert_eq!(count(named("grass")), 2, "the grass tile and its pad");
}

#[test]
fn a_water_brush_is_water_and_not_a_wall() {
    // The pool has to be swimmable: a texture path that only half matched would
    // leave it solid, and the player would walk on the water.
    let path = maps_dir().join(format!("{LAB_VMF}.vmf"));
    let source = std::fs::read_to_string(&path).expect("the vmf map is shipped");
    let file = engine::physics::vmf::parse(&source).expect("and parses");
    let (brushes, _, _) = engine::physics::vmf::to_map_data(&file);
    assert_eq!(
        brushes
            .iter()
            .filter(|b| b.contents == engine::physics::trace::CONTENTS_WATER)
            .count(),
        2,
        "the pool and the water tile"
    );
    // And the trigger volume must not be solid.
    assert_eq!(
        brushes
            .iter()
            .filter(|b| b.contents == engine::physics::trace::CONTENTS_TRIGGER)
            .count(),
        1,
        "the trigger volume"
    );
}

#[test]
fn every_format_produces_the_same_world_from_the_same_boxes() {
    // The compiler has to agree with the text formats, or a map would change shape
    // depending on which file happened to be newer.
    let path = maps_dir().join(format!("{LAB_VMF}.vmf"));
    let source = std::fs::read_to_string(&path).expect("the vmf map is shipped");
    let file = engine::physics::vmf::parse(&source).expect("and parses");
    let (brushes, lights, spawn, sun) =
        engine::physics::vmf::to_map_data_with_sun(&file);
    let parsed = engine::physics::map::MapData {
        spawn,
        brushes,
        lights,
        surfaces: Vec::new(),
        material_names: Vec::new(),
        named_materials: Vec::new(),
        sun,
    };

    let bytes = engine::physics::bspfile::write(&parsed);
    let decoded = engine::physics::bspfile::read(&bytes).expect("should read back");
    assert_eq!(decoded.brushes.len(), parsed.brushes.len());
    for (was, now) in parsed.brushes.iter().zip(decoded.brushes.iter()) {
        assert_eq!(now.bounds.mins, was.bounds.mins);
        assert_eq!(now.bounds.maxs, was.bounds.maxs);
    }
}

/// A file shaped like a real Hammer export, including a curved surface.
///
/// This is the shape that used to fail: the patch's numbers were read as brush
/// planes, the brush that came out of them enclosed nothing, and the whole file was
/// refused - which reached the player as "my map does nothing".
#[test]
fn a_map_with_a_curved_surface_still_loads_its_geometry() {
    let text = r#"
{
    "classname" "worldspawn"
    "id" "1"
    {
        brushDef
        {
            ( 1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( -1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 1 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 -1 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 1 0 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 -1 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
        }
    }
    {
        patchDef2
        {
            ( -256 -256 0 256 ) ( 0 -1 0 ) ( 0 0 -1 ) 12 12 0 0 3
            ( -128 -128 128 384 ) ( 0 -1 0 ) ( 0 0 -1 ) 12 12 0 0 1
        }
    }
}
{
    "classname" "info_player_start"
    "origin" "0 0 1"
}
"#;
    let file = engine::physics::vmf::parse(text).expect("should parse");
    let (brushes, _, spawn) = engine::physics::vmf::to_map_data(&file);
    assert_eq!(brushes.len(), 1, "the floor should survive the patch");
    assert_eq!(spawn, engine::math::Vec3::new(0.0, 0.0, 1.0));
    // And the player is told, rather than the file failing quietly.
    assert_eq!(file.warnings.len(), 1, "the patch should be reported");
    assert!(
        file.warnings[0].contains("curved"),
        "the warning should say why: {}",
        file.warnings[0]
    );
}

#[test]
fn a_brush_that_cannot_be_built_is_skipped_and_not_fatal() {
    // Two planes enclose a wedge and nothing else. Refusing the file would throw
    // away every other brush in the map over one bad one.
    let text = r#"
{
    "classname" "worldspawn"
    {
        brushDef
        {
            ( 1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( -1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 1 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 -1 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 1 0 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 -1 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
        }
    }
    {
        brushDef
        {
            ( 1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( -1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
        }
    }
}
"#;
    let file = engine::physics::vmf::parse(text).expect("should parse");
    let (brushes, _, _) = engine::physics::vmf::to_map_data(&file);
    assert_eq!(brushes.len(), 1, "the good brush still loads");
    assert_eq!(file.warnings.len(), 1, "the bad one is reported");
    assert!(
        file.warnings[0].contains("at least three planes"),
        "unhelpful: {}",
        file.warnings[0]
    );
}

#[test]
fn a_real_shipped_map_wires_its_triggers_to_something() {
    // `sp1_intromap2` is a genuine Source map that survived the parser, and it wires
    // everything through `connections`. If targets do not resolve on a real map, every
    // trigger in it is dead, so this is the check that matters most.
    let path = maps_dir().join("sp1_intromap2.vmf");
    let Ok(source) = std::fs::read_to_string(&path) else {
        // Not every checkout has the sample maps, and a missing fixture is not a
        // failure of the engine.
        return;
    };
    let file = engine::physics::vmf::parse(&source).expect("a real Source map parses");
    let entities = engine::entity::Entities::from_file(&file);

    let triggers = entities
        .iter()
        .filter(|e| e.is_trigger())
        .count();
    assert!(
        triggers > 0,
        "{} has triggers and they should be built",
        path.display()
    );

    assert!(
        entities
            .notes
            .iter()
            .any(|note| note.contains("trigger")),
        "{} should report its triggers: {:?}",
        path.display(),
        entities.notes
    );
    // This map drives its decals and sounds, which this engine has no behaviour for.
    // The point is that it is *counted and reported*, not that everything is supported.
    let unresolved = entities
        .notes
        .iter()
        .any(|note| note.contains("does not do yet"));
    assert!(
        unresolved,
        "{} drives decals and sounds: {:?}",
        path.display(),
        entities.notes
    );
}

#[test]
fn a_player_spawned_at_the_showcase_spawn_lands_instead_of_falling_forever() {
    // The symptom, tested rather than described. A spawn that is clear of geometry but has
    // no floor under it drops the player out of the world, and from inside the world that
    // looks like "the map put me under itself". Simulated with the movement code the game
    // actually uses, from the spawn the file names.
    let path = maps_dir().join("rain_valley.vmf");
    let Ok(source) = std::fs::read_to_string(path) else {
        return;
    };
    let file = engine::physics::vmf::parse(&source).expect("the showcase map parses");
    let (brushes, _lights, spawn) = engine::physics::vmf::to_map_data(&file);
    let mut world = CollisionWorld::new();
    world.set_brushes(brushes);

    let mut state = engine::physics::movement::MoveState::standing(spawn);
    let config = engine::physics::movement::MoveConfig::default();
    let idle = engine::core::types::UserCmd::default();
    let dt = 1.0 / 66.0;

    let mut lowest = state.origin.z;
    for _ in 0..600 {
        engine::physics::movement::player_move(&world, &mut state, &idle, dt, &config);
        lowest = lowest.min(state.origin.z);
        if state.on_ground {
            break;
        }
    }

    assert!(
        state.on_ground,
        "the player is still falling after ten seconds, from {spawn:?} down to {lowest}"
    );
    // Down at the bottom of the terrace would mean they fell through it, and the floor
    // of the whole level is another 512 units below that.
    assert!(
        state.origin.z > spawn.z - 128.0,
        "the player ended up at {:?}, far below the spawn at {spawn:?}",
        state.origin.z
    );
}

#[test]
fn the_atrium_is_a_building_somebody_can_stand_in_and_shoot() {
    // The level the people and the pistol are for. Its job is to be a building with people
    // in it, so every part of that is checked: geometry that encloses the player, a spawn
    // inside it, people on the floor, and a line of sight between the two.
    let path = maps_dir().join("atrium.vmf");
    let Ok(source) = std::fs::read_to_string(path) else {
        // Generated by tools\make_atrium_map.ps1 and not in every checkout.
        return;
    };
    let file = engine::physics::vmf::parse(&source).expect("the atrium parses");
    let (brushes, lights, spawn) = engine::physics::vmf::to_map_data(&file);

    let mut world = CollisionWorld::new();
    world.set_brushes(brushes.clone());
    let hull = engine::physics::trace::Hull::player_stand();

    // A room, not a corridor: the spawn is inside it, there is a floor under it, and there
    // is a lid over it. All three, because a shell with any one of them missing is what
    // "the level let me fall out of the world" looks like.
    assert!(
        !world.point_solid(spawn, hull),
        "the spawn at {spawn:?} is inside a wall"
    );
    assert!(
        world.spawn_has_ground(spawn, hull),
        "the spawn at {spawn:?} has nothing under it"
    );
    let ceiling = spawn + engine::math::Vec3::new(0.0, 0.0, 160.0);
    assert!(
        world.point_solid(ceiling, hull),
        "there should be something over the spawn, not open sky"
    );

    // The building is sealed: a player who walks in any direction from the middle runs
    // into a wall rather than out into the void. Checked at the four walls rather than
    // everywhere, which is what "a room" means without a mesh of every point.
    let middle = engine::math::Vec3::new(0.0, 0.0, 9.0);
    for direction in [
        engine::math::Vec3::new(4000.0, 0.0, 0.0),
        engine::math::Vec3::new(-4000.0, 0.0, 0.0),
        engine::math::Vec3::new(0.0, 4000.0, 0.0),
        engine::math::Vec3::new(0.0, -4000.0, 0.0),
    ] {
        let trace = world.trace_line(middle, middle + direction);
        assert!(trace.hit(), "the building is open towards {direction:?}");
    }

    // The people, read out of the same file the game reads.
    let npcs = engine::npc::Npcs::from_file(&file.entities);
    assert_eq!(
        npcs.people.len(),
        13,
        "the atrium is meant to be busy, found {}",
        npcs.people.len()
    );
    assert_eq!(npcs.alive(), npcs.people.len(), "and they all start standing");

    // Every one of them is on the floor rather than in it or in the air, because a person
    // who starts inside the level cannot be shot and cannot be seen.
    for person in &npcs.people {
        assert!(
            !world.point_solid(person.origin + engine::math::Vec3::new(0.0, 0.0, 36.0), person.hull()),
            "{} at {:?} is inside the geometry",
            person.kind,
            person.origin
        );
        assert!(
            world.spawn_has_ground(person.origin, person.hull()),
            "{} at {:?} has nothing under them",
            person.kind,
            person.origin
        );
    }

    // And somebody is in front of the player, so the pistol has a target the moment the
    // level starts rather than after a walk across the building.
    let eye = spawn + engine::math::Vec3::new(0.0, 0.0, 64.0);
    let hit = npcs.trace(
        eye,
        engine::math::Vec3::new(1.0, 0.0, 0.0),
        4096.0,
        None,
    );
    assert!(hit.is_some(), "nobody is in front of the spawn at {spawn:?}");

    assert!(
        lights.len() >= 10,
        "an interior needs lamps, found {}",
        lights.len()
    );
}

#[test]
fn a_converted_map_still_has_its_people() {
    // The trap this catches: a `.bsp` is newer than the `.vmf` beside it, so the game
    // loads the compiled geometry, and the entity file is found separately. If that second
    // lookup is wrong, the level loads perfectly and is *empty* - no doors, no triggers
    // and nobody to shoot, with nothing on screen to say so.
    let (_, source) = mapfile::load("atrium");
    let path = mapfile::text_source("atrium")
        .expect("the atrium should have an editable form next to its compile");
    assert!(
        path.extension().is_some_and(|e| e.eq_ignore_ascii_case("vmf")),
        "people only exist in the .vmf, but it found {path:?}"
    );

    let text = std::fs::read_to_string(&path).expect("reading the vmf");
    let file = engine::physics::vmf::parse(&text).expect("it parses");
    let npcs = engine::npc::Npcs::from_file(&file.entities);
    assert_eq!(
        npcs.people.len(),
        13,
        "{path:?} should still hold the atrium's people"
    );

    // And the geometry the game actually loads has to be the same level, not the demo.
    let (loaded, _) = mapfile::load("atrium");
    assert!(
        loaded.brushes.len() >= 30,
        "the atrium should have walls, found {} brushes from {source:?}",
        loaded.brushes.len()
    );
}

#[test]
fn the_atrium_is_converted_to_the_text_format_too() {
    // The same level in the form the editor opens, and in the binary the game prefers -
    // because a level that only exists as a `.vmf` cannot be edited and a level that only
    // exists as a `.bsp` has nobody in it.
    let Ok(source) = std::fs::read_to_string(maps_dir().join("atrium.map")) else {
        return;
    };
    let parsed = map::parse(&source).expect("the converted atrium parses");
    assert!(parsed.brushes.len() >= 30, "{} brushes", parsed.brushes.len());
    assert!(parsed.lights.len() >= 10, "{} lamps", parsed.lights.len());

    // And it round-trips, so saving it from the editor changes nothing.
    let written = map::write(&parsed, &[]);
    let reread = map::parse(&written).expect("the written atrium parses");
    assert_eq!(reread.brushes.len(), parsed.brushes.len());
    assert_eq!(reread.spawn, parsed.spawn);
}

#[test]
fn the_showcase_level_loads_and_has_something_to_do() {
    // `rain_valley` is the level the PBR textures and the rain are meant to be seen
    // in, so it is worth checking that it survives the parser on its own: a file that
    // only works when someone is watching is not a fixture.
    let path = maps_dir().join("rain_valley.vmf");
    let Ok(source) = std::fs::read_to_string(path) else {
        // Generated by tools\make_showcase_map.ps1 and not in every checkout.
        return;
    };
    let file = engine::physics::vmf::parse(&source).expect("the showcase map parses");
    let (brushes, lights, spawn) = engine::physics::vmf::to_map_data(&file);

    assert!(brushes.len() >= 20, "only {} brushes", brushes.len());
    assert!(lights.len() >= 8, "only {} lamps", lights.len());

    // The spawn has to be clear, or the level loads and traps the player in a wall.
    let mut world = CollisionWorld::new();
    world.set_brushes(brushes.clone());
    assert!(
        !world.point_solid(spawn, engine::physics::trace::Hull::player_stand()),
        "the spawn is inside geometry"
    );
    // And there has to be something to land on. A spawn that is clear but floating drops
    // the player into the void, which reads as a broken map rather than a bad spawn - so
    // this is asserted for both formats the level ships in.
    assert!(
        world.spawn_has_ground(spawn, engine::physics::trace::Hull::player_stand()),
        "the spawn at {spawn:?} has nothing under it"
    );

    // The `.map` beside it is what the editor opens and what the game falls back to. It
    // is generated by `cargo run --example convert_map -- rain_valley`, and it has to
    // agree with the `.vmf` it came from.
    let Ok(text) = std::fs::read_to_string(maps_dir().join("rain_valley.map")) else {
        eprintln!("rain_valley.map is not there; run the convert_map binary");
        return;
    };
    let converted = engine::physics::map::parse(&text).expect("the converted map parses");
    assert_eq!(
        converted.spawn, spawn,
        "the converted map moved the spawn; regenerate it"
    );
    assert!(
        converted.brushes.len() >= brushes.len(),
        "the conversion lost brushes: {} became {}",
        brushes.len(),
        converted.brushes.len()
    );
    let mut converted_world = CollisionWorld::new();
    converted_world.set_brushes(converted.brushes.clone());
    assert!(
        converted_world.spawn_has_ground(converted.spawn, engine::physics::trace::Hull::player_stand()),
        "the converted map lost the floor under its spawn"
    );

    // Every material in the palette has a generated texture set, so a level that shows
    // all of them is the only way to find out that one of those maps is wrong.
    let mut used = std::collections::BTreeSet::new();
    for brush in &brushes {
        used.insert(brush.material);
    }
    assert!(
        used.len() >= 6,
        "the showcase should use most of the palette, saw {used:?}"
    );

    // And it must have something that moves, or it is a diorama rather than a level.
    let entities = engine::entity::Entities::from_file(&file);
    assert!(
        entities.iter().any(|e| e.blocks_player()),
        "no door or lift"
    );
    assert!(entities.iter().any(|e| e.is_trigger()), "no trigger");
    assert!(
        !entities
            .notes
            .iter()
            .any(|note| note.contains("does not do yet")),
        "every target should resolve: {:?}",
        entities.notes
    );
}

#[test]
fn a_map_written_by_the_engine_reads_back_the_same() {
    // A `.map` that cannot be re-read is not editable: hand-tuning a line and saving
    // would either lose it or fail outright. The writer and the parser have to agree,
    // and the only way to know is to round-trip.
    let original = r#"
// A hand-written level, with the things a map can hold.
brush "concrete" mins ( -512 -512 -64 ) maxs ( 512 512 0 ) light 1.0
brush "brick" mins ( -512 -512 0 ) maxs ( -480 512 128 ) light 0.75 contents solid entity 3
brush "water" mins ( 0 0 0 ) maxs ( 256 256 32 ) light 1.0 contents water
brush "debug" mins ( 100 100 0 ) maxs ( 132 132 32 ) light 1.0 contents trigger
light ( 0 0 192 ) color ( 1.0 0.94 0.82 ) radius 320 intensity 1.4
light ( 200 0 96 ) color ( 0.5 0.6 1.0 ) radius 128 intensity 0.8
spawn ( 64 64 1 )
"#;
    let parsed = engine::physics::map::parse(original).expect("the original parses");
    let written = engine::physics::map::write(&parsed, &[]);
    let reread = engine::physics::map::parse(&written)
        .unwrap_or_else(|e| panic!("the written form does not parse: {e}\n{written}"));

    assert_eq!(reread.spawn, parsed.spawn, "spawn moved:\n{written}");
    assert_eq!(reread.brushes.len(), parsed.brushes.len(), "brush count");
    for (a, b) in parsed.brushes.iter().zip(reread.brushes.iter()) {
        assert_eq!(a.bounds.mins, b.bounds.mins, "mins moved");
        assert_eq!(a.bounds.maxs, b.bounds.maxs, "maxs moved");
        assert_eq!(a.material, b.material, "material moved");
        assert_eq!(a.contents, b.contents, "contents moved");
        assert_eq!(a.entity, b.entity, "entity moved");
        assert!((a.light - b.light).abs() < 0.01, "light moved");
    }
    for (a, b) in parsed.lights.iter().zip(reread.lights.iter()) {
        assert_eq!(a.position, b.position, "lamp moved");
        assert_eq!(a.color, b.color, "lamp colour moved");
        assert!((a.radius - b.radius).abs() < 0.01, "lamp radius moved");
        assert!((a.intensity - b.intensity).abs() < 0.01, "lamp power moved");
    }
}

#[test]
fn writing_a_map_twice_produces_the_same_text() {
    // Otherwise every save rewrites the whole file and a map cannot be reviewed in a
    // diff, which is the reason it is a text format at all.
    let text = std::fs::read_to_string(maps_dir().join("test_lab.map")).expect("the text map is shipped");
    let parsed = engine::physics::map::parse(&text).expect("and parses");
    let once = engine::physics::map::write(&parsed, &[]);
    let twice = engine::physics::map::write(
        &engine::physics::map::parse(&once).expect("the first write parses"),
        &[],
    );
    assert_eq!(once, twice);
}

#[test]
fn a_written_map_keeps_the_name_of_a_material_it_does_not_know() {
    // A brush naming something outside the palette is written as the index it resolved
    // to, so saving does not quietly turn it into concrete. Turning an unknown surface
    // into a different one is worse than showing the debug material.
    let text = r#"
brush "not_a_real_material" mins ( 0 0 0 ) maxs ( 64 64 64 ) light 1.0
spawn ( 0 0 1 )
"#;
    let parsed = engine::physics::map::parse(text).expect("it parses");
    let brush = &parsed.brushes[0];
    assert_eq!(brush.material, 8, "an unknown name is the debug material");
    let written = engine::physics::map::write(&parsed, &[]);
    assert!(
        written.contains("not_a_real_material") || written.contains("\"8\""),
        "the material should survive the round trip:\n{written}"
    );
}

#[test]
fn moving_entities_are_written_as_comments_rather_than_dropped() {
    // The `.map` format has no entity section, so a door has nowhere to go. Writing it
    // as a comment means the file is honest about what it left out, and a map that
    // silently loses its doors on save is worse than one that never had any.
    let vmf = std::fs::read_to_string(maps_dir().join("rain_valley.vmf"));
    let Ok(vmf) = vmf else {
        return;
    };
    let file = engine::physics::vmf::parse(&vmf).expect("the showcase map parses");
    let (brushes, lights, spawn, sun) =
        engine::physics::vmf::to_map_data_with_sun(&file);
    let data = engine::physics::MapData {
        spawn,
        brushes,
        lights,
        surfaces: Vec::new(),
        material_names: Vec::new(),
        named_materials: Vec::new(),
        sun,
    };
    let written = engine::physics::map::write(&data, &file.entities);
    assert!(
        written.contains("func_door"),
        "the door should be written as a comment:\n{written}"
    );
    assert!(written.contains("targetname"), "and its keys with it");
    assert!(
        written.contains("brush \"concrete\"") || written.contains("brush \"grass\""),
        "and the geometry too:\n{written}"
    );
    // And it still loads, comments and all.
    engine::physics::map::parse(&written).expect("a written map loads");
}

#[test]
fn the_map_listing_names_what_the_game_can_load() {
    // The answer to "why does my map not load" is usually that it is not where the
    // game looks, so the listing has to actually list something.
    let available = engine::physics::mapfile::available();
    let names: Vec<&str> = available.iter().map(|(name, _)| name.as_str()).collect();
    assert!(names.contains(&"test_hall"), "{names:?}");
    assert!(names.contains(&"test_lab"), "{names:?}");
    assert!(names.contains(&"test_lab_vmf"), "{names:?}");

let looked = engine::physics::mapfile::searched_directories();
    assert!(!looked.is_empty());
    assert!(
        looked.iter().any(|path| path.ends_with("maps")),
        "should name a maps directory: {looked:?}"
    );
}

#[test]
fn a_shipped_map_that_survives_the_parser_also_gives_the_engine_something_to_do() {
    // `test_lab_vmf` has a platform, so it is the map that proves the whole path:
    // parse, classify, place, and publish as something solid the player can stand on.
    let path = maps_dir().join(format!("{LAB_VMF}.vmf"));
    let source = std::fs::read_to_string(&path).expect("the vmf map is shipped");
    let file = engine::physics::vmf::parse(&source).expect("and parses");
    let mut entities = engine::entity::Entities::from_file(&file);
    assert!(
        !entities.is_empty(),
        "{} should have entities, not just geometry",
        path.display()
    );

    let listing = entities.listing();
    assert!(
        listing.iter().any(|line| line.contains("func_plat")),
        "expected the platform in {listing:?}"
    );
    assert!(
        !entities
            .notes
            .iter()
            .any(|note| note.contains("not in the map")),
        "every target in {} should resolve: {:?}",
        path.display(),
        entities.notes
    );

    // The platform must be solid in the world the player actually walks into, or it
    // is a thing that exists only in a list.
    let (brushes, _, _) = engine::physics::vmf::to_map_data(&file);
    let mut world = CollisionWorld::new();
    world.set_brushes(brushes);
    entities.publish(&mut world, None);

    let plat = entities
        .iter()
        .find(|e| e.classname == "func_plat")
        .expect("the platform");
    let seat = plat.bounds().mins + engine::math::Vec3::new(4.0, 4.0, 4.0);
    assert!(
        world.point_solid(seat, engine::physics::trace::Hull::player_stand()),
        "standing on the platform should be solid at {seat:?}"
    );
}

#[test]
fn a_text_map_has_no_entities_and_the_game_says_so_rather_than_pretending() {
    // The box `.map` format has no entity section. A level that loads from one walks,
    // but nothing in it moves, and the console has to be honest about that instead of
    // leaving the player wondering why the door is a wall.
    let path = maps_dir().join("test_lab.map");
    let parsed = engine::physics::map::parse(
        &std::fs::read_to_string(path).expect("the text map is shipped"),
    )
    .expect("and parses");
    let empty = engine::physics::vmf::VmfFile::default();
    let entities = engine::entity::Entities::from_file(&empty);
    assert!(entities.is_empty());
    assert!(entities.colliders().is_empty());
    // A tile of every material the palette knows, so a new one cannot be added and then
    // never once seen.
    assert_eq!(parsed.brushes.len(), 69);
}

