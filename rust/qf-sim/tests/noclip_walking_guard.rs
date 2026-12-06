use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    mem::size_of,
};

use qf_math::{Vec3, ViewAngles};
use qf_sim::{
    entities::{BrushModels, MapEntities},
    movement::{
        player::NoclipPlayer,
        pmove::{PmEvent, PmTrace, PmoveWorld, PredictedEvent},
        walk::{WalkCommand, WalkPlayer},
    },
};

const EVENT_COUNT: usize = 32_768;
const LARGE_ALLOCATION: usize = EVENT_COUNT * size_of::<PredictedEvent>();

thread_local! {
    static LARGE_ALLOCATIONS: Cell<Option<usize>> = const { Cell::new(None) };
}

struct CountingAllocator;

fn record(size: usize) {
    if size >= LARGE_ALLOCATION {
        let _ = LARGE_ALLOCATIONS.try_with(|count| {
            if let Some(value) = count.get() {
                count.set(Some(value + 1));
            }
        });
    }
}

// Allocations are forwarded unchanged; the thread-local counter only observes their size.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        record(size);
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

struct EmptyWorld;

impl BrushModels for EmptyWorld {
    fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
        false
    }
}

impl PmoveWorld for EmptyWorld {
    fn trace(&self, _: Vec3, _: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        PmTrace::miss(end)
    }

    fn point_contents(&self, _: Vec3) -> u32 {
        0
    }
}

#[test]
fn noclip_movement_skips_cloning_the_walker_in_the_walking_pass() {
    let world = EmptyWorld;
    let mut map = MapEntities::spawn(&[], &world);
    let mut player = WalkPlayer::from_noclip(&NoclipPlayer {
        position: Vec3::ZERO,
        view_angles: ViewAngles::ZERO,
    });
    player.events = vec![
        PredictedEvent {
            event: PmEvent::Jump,
            parameter: 0,
        };
        EVENT_COUNT
    ];
    map.set_player(0, player);
    map.set_movement_locked(false);
    map.set_noclip(0, true);
    map.push_input(
        0,
        WalkCommand {
            forward: 1.0,
            ..WalkCommand::default()
        },
    );
    for time in [8, 16, 24] {
        map.tick_players(&world, &world, time).unwrap();
    }
    let before = map.player(0).unwrap().state.origin;

    LARGE_ALLOCATIONS.with(|count| count.set(Some(0)));
    let result = map.tick_players(&world, &world, 32);
    let allocations = LARGE_ALLOCATIONS.with(|count| count.replace(None).unwrap());

    result.unwrap();
    let player = map.player(0).unwrap();
    assert!(player.state.origin.x > before.x);
    assert_eq!(player.events.len(), EVENT_COUNT);
    assert_eq!(allocations, 0, "the walking pass cloned the noclip walker");
}
