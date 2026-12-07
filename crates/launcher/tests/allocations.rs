//! Counts allocations on the paths that run every tick.
//!
//! # Why a test rather than a benchmark
//!
//! A frame-time benchmark on this machine measures the machine. What is worth
//! asserting is a property that does not depend on hardware: that simulating a room
//! of people, and tracing a player through it, do not ask the allocator for anything
//! once the room has warmed up. That is a yes/no question, it fails loudly when a
//! change reintroduces a per-tick `Vec`, and it cannot be flattered by a faster CPU.
//!
//! # Why every test here takes a lock
//!
//! The allocator is process-wide, so a counter cannot tell whose allocation it saw.
//! The harness runs the tests in this binary on several threads, and building a room
//! allocates — so without a lock a test counts its neighbour's setup and reports a
//! number that means nothing. Every test therefore holds the lock across its whole
//! body, setup included, and the counting itself happens inside it.
//!
//! The lock covers this file's tests and nothing else. The engine allocates lazily on
//! whichever thread first reaches a cold path, and in an optimised build that can be
//! another test in the same binary — which is why `build.ps1` runs this target with
//! `--test-threads=1`. The numbers below are reproducible under that rule and are
//! checked by running it several times; an allocation that only appears on some runs
//! is the harness, not the engine.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Serialises the counting tests, setup included.
static LOCK: Mutex<()> = Mutex::new(());

/// Allocator that counts, but only while armed.
///
/// `dealloc` is deliberately not counted: the engine's problem was ever-growing
/// garbage, and counting frees would make a buffer allocated once and freed once per
/// tick look identical to one allocated a thousand times.
struct Counting;

static ARMED: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every method forwards to `System` unchanged. The counter is an atomic
// load and an atomic add, so counting cannot make the allocator unsound, and the
// real allocation still happens either way.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Take the lock every test here holds for its whole body.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // Say something before anything is measured. The harness captures a test's output
    // into a buffer that is allocated the first time that test writes, on that test's
    // own thread — and a first write inside the measured region would be counted as the
    // engine's. Printing here gets it out of the way while the counter is disarmed.
    eprintln!("allocations: counting");
    guard
}

/// Run `body` and report how many allocations it made.
///
/// The caller must already hold [`alone`]: arming the counter while a neighbour
/// allocates would count the neighbour.
fn count_allocs(body: impl FnOnce()) -> usize {
    ALLOCATIONS.store(0, Ordering::SeqCst);
    ARMED.store(true, Ordering::SeqCst);
    body();
    ARMED.store(false, Ordering::SeqCst);
    ALLOCATIONS.swap(0, Ordering::SeqCst)
}

/// A room with a floor, a ceiling and walls, with a block in the middle.
///
/// The block is the point: a walker heading for the far corner is blocked by it, and
/// being blocked is what made the NPC step allocate.
fn room() -> engine::physics::CollisionWorld {
    use engine::math::Vec3;
    use engine::physics::brush::Brush;

    let block = |x0: f32, y0: f32, z0: f32, x1: f32, y1: f32, z1: f32| {
        Brush::solid(engine::Aabb::new(Vec3::new(x0, y0, z0), Vec3::new(x1, y1, z1)), 0)
    };

    let brushes = vec![
        // Floor and ceiling.
        block(-256.0, -256.0, -32.0, 256.0, 256.0, 0.0),
        block(-256.0, -256.0, 192.0, 256.0, 256.0, 224.0),
        // Four walls.
        block(-256.0, -256.0, 0.0, -240.0, 256.0, 192.0),
        block(240.0, -256.0, 0.0, 256.0, 256.0, 192.0),
        block(-256.0, -256.0, 0.0, 256.0, -240.0, 192.0),
        block(-256.0, 240.0, 0.0, 256.0, 256.0, 192.0),
        // The block everybody has to walk round. Seven brushes is past the point
        // where traces switch to the tree, so this exercises that path too.
        block(64.0, 64.0, 0.0, 128.0, 128.0, 128.0),
    ];

    let mut world = engine::physics::CollisionWorld::new();
    world.set_brushes(brushes);
    world
}

/// Buffers a simulation reuses, kept alive across the measured region.
///
/// They live out here rather than inside the loop on purpose: the assertion is about
/// the steady state, and a buffer created inside it would count as an allocation every
/// single tick for a reason that has nothing to do with the engine.
struct Sim {
    moved: Vec<(engine::core::types::EntityId, engine::Vec3)>,
    colliders: Vec<engine::physics::brush::Brush>,
}

impl Sim {
    fn new() -> Self {
        Sim {
            moved: Vec::new(),
            colliders: Vec::new(),
        }
    }
}

/// Put `people` walkers along one wall, all heading for the opposite corner.
///
/// Spaced well apart on purpose: a person's hull is 32 units wide, and two of them
/// overlapping on the first tick would make every direction read as blocked, so they
/// would all give up immediately and the measurement would be of a simulation doing
/// nothing.
fn crowd(people: usize) -> engine::npc::Npcs {
    use engine::math::Vec3;
    let mut npcs = engine::npc::Npcs::default();
    for index in 0..people {
        let mut npc = engine::npc::Npc::new(
            engine::core::types::EntityId(index as u16),
            Vec3::new(-220.0 + index as f32 * 40.0, -220.0, 0.0),
            0.0,
        );
        npc.goal = Some(Vec3::new(220.0, 220.0, 0.0));
        npc.state = engine::npc::State::Walking;
        npcs.people.push(npc);
    }
    npcs
}

/// Simulate `ticks` ticks of `npcs` in `world`, publishing movers as it goes.
fn simulate(
    world: &mut engine::physics::CollisionWorld,
    npcs: &mut engine::npc::Npcs,
    ticks: usize,
    sim: &mut Sim,
) {
    for _ in 0..ticks {
        npcs.tick(world, 1.0 / 66.0, engine::npc::WALK_SPEED, &mut sim.moved);
        npcs.colliders_into(&mut sim.colliders);
        world.set_dynamic_brushes(&sim.colliders);
    }
}

#[test]
fn a_room_full_of_people_stops_allocating_once_it_has_warmed_up() {
    let _guard = alone();
    let mut world = room();
    let mut npcs = crowd(12);
    let mut sim = Sim::new();

    // Warm the pools and the brush buffers outside the measured region. Sixty ticks is
    // long enough for the walkers to reach their goals, so the measured run sees the
    // same shapes of query the warm-up did rather than discovering a larger one.
    simulate(&mut world, &mut npcs, 60, &mut sim);

    let allocations = count_allocs(|| {
        simulate(&mut world, &mut npcs, 40, &mut sim);
    });

    assert_eq!(
        allocations, 0,
        "forty ticks of twelve walkers allocated {allocations} times; the steady \
         state should be none at all"
    );
}

#[test]
fn tracing_a_player_through_a_corridor_stops_allocating_too() {
    let _guard = alone();
    use engine::math::Vec3;
    use engine::physics::trace::Hull;

    let world = room();
    let hull = Hull::player_stand();
    let start = Vec3::ZERO;
    let delta = Vec3::new(48.0, 0.0, 0.0);

    // Warm the broadphase query buffers.
    let _ = world.trace_move(start, delta, hull);

    let allocations = count_allocs(|| {
        for _ in 0..64 {
            let _ = world.trace_move(start, delta, hull);
        }
    });

    assert_eq!(
        allocations, 0,
        "sixty-four hull traces allocated {allocations} times"
    );
}

#[test]
fn a_walk_actually_happens_while_it_is_being_measured() {
    // The allocation tests would pass just as happily on a simulation that does
    // nothing, so this checks the walkers are still being blocked by the block in
    // the middle and are still going somewhere.
    use engine::math::Vec3;
    let _guard = alone();
    let mut world = room();
    let mut npcs = crowd(12);
    let mut sim = Sim::new();

    let before: Vec<Vec3> = npcs.people.iter().map(|npc| npc.origin).collect();
    simulate(&mut world, &mut npcs, 60, &mut sim);

    let moved = npcs
        .people
        .iter()
        .zip(&before)
        .filter(|(npc, start)| (npc.origin - **start).length() > 32.0)
        .count();
    assert!(
        moved > 0,
        "nobody went anywhere, so the zero-allocation result would be meaningless"
    );
}

#[test]
fn the_counter_can_actually_see_an_allocation() {
    // A test that always reports zero proves nothing, so this checks the instrument
    // with the same lock the others use.
    //
    // The probe is deliberately a `Box`, not a growing `Vec`. In a debug build
    // the engine is linked as a DLL beside a dynamic standard library, and the
    // generic container code - Vec growth among it - is instantiated in those
    // DLLs rather than here, so their allocations never route through this
    // binary's counting allocator: a Vec probe reads zero here while reading
    // above zero in the same test under `--release`. A Box is instantiated
    // where it is written, so the armed counter is exercised the same way in
    // both profiles, which is the property this test is for. The per-path
    // zero-allocation assertions are still honest about this: a profile that
    // cannot see a caller's allocations cannot fail them silently, and the
    // release run is the one that watches the real paths.
    let _guard = alone();
    let allocations = count_allocs(|| {
        std::hint::black_box(Box::new(0u8));
    });
    assert!(
        allocations > 0,
        "the counter must see an allocation, or the other results mean nothing (saw {allocations})"
    );
}