//! The goals that a pathfinder can try to reach.

use std::{
    f32::consts::SQRT_2,
    fmt::{self, Debug},
};

use azalea_core::position::{BlockPos, Vec3};
use azalea_world::ChunkStorage;
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use super::costs::{COST_HEURISTIC, FALL_N_BLOCKS_COST, JUMP_ONE_BLOCK_COST};
use crate::pathfinder::{
    costs::{JUMP_PENALTY, SPRINT_ONE_BLOCK_COST, WALK_ONE_BLOCK_COST},
    moves::BARITONE_COMPAT,
};

pub trait Goal: Debug + Send + Sync {
    #[must_use]
    fn heuristic(&self, n: BlockPos) -> f32;
    #[must_use]
    fn success(&self, n: BlockPos) -> bool;
}

/// Move to the given block position.
///
/// If you're converting to a `BlockPosGoal` from a [`Vec3`], you should move
/// the Y up by 0.5 to avoid the pathfinding destroying the final block if it's
/// non-full like farmland.
///
/// ```
/// # use azalea::{prelude::*, pathfinder::goals::BlockPosGoal};
/// # fn example(bot: &Client, entity_position: azalea::Vec3) {
/// bot.start_goto(BlockPosGoal(entity_position.up(0.5).into()));
/// # }
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(Deserialize, Serialize))]
pub struct BlockPosGoal(pub BlockPos);
impl Goal for BlockPosGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        let dx = (self.0.x - n.x) as f32;
        let dy = (self.0.y - n.y) as f32;
        let dz = (self.0.z - n.z) as f32;

        xz_heuristic(dx, dz) + y_heuristic(dy)
    }
    fn success(&self, n: BlockPos) -> bool {
        n == self.0
    }
}

fn xz_heuristic(dx: f32, dz: f32) -> f32 {
    let x = dx.abs();
    let z = dz.abs();

    // Swap `x` and `z` depending on the size.
    let (diagonal, straight) = if x < z { (x, z - x) } else { (z, x - z) };

    (diagonal * SQRT_2 + straight) * COST_HEURISTIC
}

/// Move to the given block position, ignoring the y-axis.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(Deserialize, Serialize))]
pub struct XZGoal {
    pub x: i32,
    pub z: i32,
}
impl Goal for XZGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        let dx = (self.x - n.x) as f32;
        let dz = (self.z - n.z) as f32;
        xz_heuristic(dx, dz)
    }
    fn success(&self, n: BlockPos) -> bool {
        n.x == self.x && n.z == self.z
    }
}
impl From<BlockPos> for XZGoal {
    fn from(block: BlockPos) -> Self {
        Self {
            x: block.x,
            z: block.z,
        }
    }
}

fn y_heuristic(dy: f32) -> f32 {
    if dy > 0. {
        if BARITONE_COMPAT {
            // this is wrong because it can be an overestimate
            return *JUMP_ONE_BLOCK_COST * dy;
        }

        // forward+up is the main way to ascend, so make sure to match that. we
        // subtract SPRINT_ONE_BLOCK_COST to cancel out the value that should've
        // been added by the xz heuristic.
        (f32::max(*JUMP_ONE_BLOCK_COST, WALK_ONE_BLOCK_COST) + JUMP_PENALTY - SPRINT_ONE_BLOCK_COST)
            * dy
    } else if dy < 0. {
        // this is also an overestimate (copied from baritone), but fixing it
        // makes perf too much worse
        (FALL_N_BLOCKS_COST[2] / 2.) * -dy
    } else {
        0.
    }
}

/// Move to the given y coordinate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(Deserialize, Serialize))]
pub struct YGoal {
    pub y: i32,
}
impl Goal for YGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        let dy = (self.y - n.y) as f32;
        y_heuristic(dy)
    }
    fn success(&self, n: BlockPos) -> bool {
        n.y == self.y
    }
}
impl From<BlockPos> for YGoal {
    fn from(block: BlockPos) -> Self {
        Self { y: block.y }
    }
}

/// Get within the given radius of the given position.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(Deserialize, Serialize))]
pub struct RadiusGoal {
    pub pos: Vec3,
    pub radius: f32,
}
impl RadiusGoal {
    pub fn new(pos: Vec3, radius: f32) -> Self {
        Self { pos, radius }
    }
}
impl Goal for RadiusGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        let n = n.center();
        let dx = (self.pos.x - n.x) as f32;
        let dy = (self.pos.y - n.y) as f32;
        let dz = (self.pos.z - n.z) as f32;

        xz_heuristic(dx, dz) + y_heuristic(dy)
    }
    fn success(&self, n: BlockPos) -> bool {
        let n = n.center();
        let dx = (self.pos.x - n.x) as f32;
        let dy = (self.pos.y - n.y) as f32;
        let dz = (self.pos.z - n.z) as f32;
        dx.powi(2) + dy.powi(2) + dz.powi(2) <= self.radius.powi(2)
    }
}

/// Do the opposite of the given goal.
#[derive(Debug)]
#[deprecated = "`InverseGoal` has poor performance and often doesn't work as expected, consider using different goals."]
pub struct InverseGoal<T: Goal>(pub T);
#[allow(deprecated)]
impl<T: Goal> Goal for InverseGoal<T> {
    fn heuristic(&self, n: BlockPos) -> f32 {
        -self.0.heuristic(n)
    }
    fn success(&self, n: BlockPos) -> bool {
        !self.0.success(n)
    }
}

/// Do either of the given goals, whichever is closer.
#[derive(Debug)]
pub struct OrGoal<T: Goal, U: Goal>(pub T, pub U);
impl<T: Goal, U: Goal> Goal for OrGoal<T, U> {
    fn heuristic(&self, n: BlockPos) -> f32 {
        self.0.heuristic(n).min(self.1.heuristic(n))
    }
    fn success(&self, n: BlockPos) -> bool {
        self.0.success(n) || self.1.success(n)
    }
}

/// Do any of the given goals, whichever is closest.
#[derive(Debug)]
pub struct OrGoals<T: Goal>(pub Vec<T>);
impl<T: Goal> Goal for OrGoals<T> {
    fn heuristic(&self, n: BlockPos) -> f32 {
        self.0
            .iter()
            .map(|goal| goal.heuristic(n))
            .min_by(|a, b| a.partial_cmp(b).unwrap())
            .unwrap_or(f32::INFINITY)
    }
    fn success(&self, n: BlockPos) -> bool {
        self.0.iter().any(|goal| goal.success(n))
    }
}

/// Try to reach both of the given goals.
#[derive(Debug)]
pub struct AndGoal<T: Goal, U: Goal>(pub T, pub U);
impl<T: Goal, U: Goal> Goal for AndGoal<T, U> {
    fn heuristic(&self, n: BlockPos) -> f32 {
        self.0.heuristic(n).max(self.1.heuristic(n))
    }
    fn success(&self, n: BlockPos) -> bool {
        self.0.success(n) && self.1.success(n)
    }
}

/// Try to reach all the given goals.
#[derive(Debug)]
pub struct AndGoals<T: Goal>(pub Vec<T>);
impl<T: Goal> Goal for AndGoals<T> {
    fn heuristic(&self, n: BlockPos) -> f32 {
        self.0
            .iter()
            .map(|goal| goal.heuristic(n))
            .max_by(|a, b| a.partial_cmp(b).unwrap())
            .unwrap_or(f32::INFINITY)
    }
    fn success(&self, n: BlockPos) -> bool {
        self.0.iter().all(|goal| goal.success(n))
    }
}

/// Move to a position where we can reach the given block.
#[derive(Clone)]
pub struct ReachBlockPosGoal {
    pub pos: BlockPos,
    pub distance: f64,
    pub chunk_storage: ChunkStorage,

    max_check_distance: i32,
}
impl ReachBlockPosGoal {
    pub fn new(pos: BlockPos, chunk_storage: ChunkStorage) -> Self {
        Self::new_with_distance(pos, 4.5, chunk_storage)
    }

    pub fn new_with_distance(pos: BlockPos, distance: f64, chunk_storage: ChunkStorage) -> Self {
        Self {
            pos,
            distance,
            chunk_storage,
            max_check_distance: (distance + 2.).ceil() as i32,
        }
    }
}
impl Goal for ReachBlockPosGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        BlockPosGoal(self.pos).heuristic(n)
    }
    fn success(&self, n: BlockPos) -> bool {
        let head = n.up(1);
        // the player's head is in the block or adjacent to it, so assume that
        // it's always reachable (we do this to account for mining)
        if head == self.pos
            || head.north(1) == self.pos
            || head.south(1) == self.pos
            || head.east(1) == self.pos
            || head.west(1) == self.pos
            || head.up(1) == self.pos
            || head.down(1) == self.pos
        {
            return true;
        }

        // only do the expensive check if we're close enough
        let distance_squared = self.pos.distance_squared_to(n);
        if distance_squared > self.max_check_distance.pow(2) {
            return false;
        }

        let eye_position = n.center_bottom().up(1.62);
        let look_direction = crate::bot::direction_looking_at(eye_position, self.pos.center());
        let block_hit_result = azalea_client::interact::pick::pick_block(
            look_direction,
            eye_position,
            &self.chunk_storage,
            self.distance,
        );

        block_hit_result.block_pos == self.pos
    }
}
impl Debug for ReachBlockPosGoal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReachBlockPosGoal")
            .field("pos", &self.pos)
            .field("distance", &self.distance)
            .field("max_check_distance", &self.max_check_distance)
            .finish()
    }
}

// ── agent_npc: where to stand to place a block ──────────────────────────────
//
// Idea from mineflayer-pathfinder's GoalPlaceBlock (MIT) and Baritone's builder (ideas only):
// stand anywhere the bot does not occupy the target cell (nor cells still to be built), and from
// whose eyes a face of a support block that touches the target is visible within reach.

/// Eye height of a standing player above its feet.
pub const EYE_HEIGHT: f64 = 1.62;

/// Points to aim at on `face` of block `support`: the face centre, then points shifted by
/// ±0.3 along the face axes and ±0.3 diagonally.
pub fn face_points(support: BlockPos, face: azalea_core::direction::Direction) -> [Vec3; 9] {
    let n = face.normal();
    let c = support.center();
    let centre = Vec3::new(
        c.x + f64::from(n.x) * 0.5,
        c.y + f64::from(n.y) * 0.5,
        c.z + f64::from(n.z) * 0.5,
    );
    // two axes lying in the face plane
    let (u, v) = if n.y != 0 {
        (Vec3::new(1., 0., 0.), Vec3::new(0., 0., 1.))
    } else if n.x != 0 {
        (Vec3::new(0., 1., 0.), Vec3::new(0., 0., 1.))
    } else {
        (Vec3::new(1., 0., 0.), Vec3::new(0., 1., 0.))
    };
    let at = |a: f64, b: f64| Vec3::new(
        centre.x + u.x * a + v.x * b,
        centre.y + u.y * a + v.y * b,
        centre.z + u.z * a + v.z * b,
    );
    [
        centre,
        at(0.3, 0.),
        at(-0.3, 0.),
        at(0., 0.3),
        at(0., -0.3),
        at(0.3, 0.3),
        at(-0.3, 0.3),
        at(0.3, -0.3),
        at(-0.3, -0.3),
    ]
}

/// The first point of `face_points(support, face)` that a ray from `eye` hits on exactly that
/// block and that face, within `reach`.
pub fn visible_face_point(
    eye: Vec3,
    support: BlockPos,
    face: azalea_core::direction::Direction,
    reach: f64,
    chunks: &ChunkStorage,
) -> Option<Vec3> {
    let n = face.normal();
    // the face must look towards the eyes
    let c = support.center();
    let to_eye = Vec3::new(eye.x - c.x, eye.y - c.y, eye.z - c.z);
    if to_eye.x * f64::from(n.x) + to_eye.y * f64::from(n.y) + to_eye.z * f64::from(n.z) <= 0.5 {
        return None;
    }
    for p in face_points(support, face) {
        let d = Vec3::new(p.x - eye.x, p.y - eye.y, p.z - eye.z);
        if (d.x * d.x + d.y * d.y + d.z * d.z).sqrt() > reach {
            continue;
        }
        let look = crate::bot::direction_looking_at(eye, p);
        let hit = azalea_client::interact::pick::pick_block(look, eye, chunks, reach + 0.5);
        if !hit.miss && hit.block_pos == support && hit.direction == face {
            return Some(p);
        }
    }
    None
}

/// Stand so that a block can be placed into `target`: not in `target`, not in `avoid` (cells
/// still to be built), and some `(support, face)` from `faces` visible from the eyes.
pub struct PlaceGoal {
    pub target: BlockPos,
    /// `(support block, its face that touches target)`.
    pub faces: Vec<(BlockPos, azalea_core::direction::Direction)>,
    pub avoid: std::collections::HashSet<BlockPos>,
    pub reach: f64,
    pub chunk_storage: ChunkStorage,
}
impl PlaceGoal {
    pub fn new(
        target: BlockPos,
        faces: Vec<(BlockPos, azalea_core::direction::Direction)>,
        avoid: std::collections::HashSet<BlockPos>,
        chunk_storage: ChunkStorage,
    ) -> Self {
        Self { target, faces, avoid, reach: 4.5, chunk_storage }
    }
    /// The visible `(support, face, aim point)` for feet at `n`, if any.
    pub fn visible_from(&self, eye: Vec3) -> Option<(BlockPos, azalea_core::direction::Direction, Vec3)> {
        self.faces.iter().find_map(|(r, f)| {
            visible_face_point(eye, *r, *f, self.reach, &self.chunk_storage).map(|p| (*r, *f, p))
        })
    }
}
impl Goal for PlaceGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        BlockPosGoal(self.target).heuristic(n)
    }
    fn success(&self, n: BlockPos) -> bool {
        let head = n.up(1);
        if n == self.target || head == self.target {
            return false;
        }
        if self.avoid.contains(&n) || self.avoid.contains(&head) {
            return false;
        }
        if self.target.distance_squared_to(n) > 36 {
            return false;
        }
        self.visible_from(n.center_bottom().up(EYE_HEIGHT)).is_some()
    }
}
impl Debug for PlaceGoal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlaceGoal")
            .field("target", &self.target)
            .field("faces", &self.faces)
            .field("avoid", &self.avoid.len())
            .finish()
    }
}

/// Stand so that a fluid source at `pos` can be scooped with an empty bucket: not in it, the
/// eyes not in it either, and a ray from the eyes to its centre hits that source first.
pub struct FluidReachGoal {
    pub pos: BlockPos,
    pub reach: f64,
    pub chunk_storage: ChunkStorage,
}
impl Goal for FluidReachGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        BlockPosGoal(self.pos).heuristic(n)
    }
    fn success(&self, n: BlockPos) -> bool {
        if n == self.pos || n.up(1) == self.pos || self.pos.distance_squared_to(n) > 36 {
            return false;
        }
        let eye = n.center_bottom().up(EYE_HEIGHT);
        fluid_hit(eye, self.pos, self.reach, &self.chunk_storage)
    }
}
impl Debug for FluidReachGoal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FluidReachGoal").field("pos", &self.pos).finish()
    }
}

/// Whether a source-only ray from `eye` towards the centre of `pos` hits the fluid at `pos`.
pub fn fluid_hit(eye: Vec3, pos: BlockPos, reach: f64, chunks: &ChunkStorage) -> bool {
    use azalea_physics::clip::{BlockShapeType, ClipContext, FluidPickType, clip};
    let target = pos.center();
    let d = Vec3::new(target.x - eye.x, target.y - eye.y, target.z - eye.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    if len > reach || len < 0.01 {
        return false;
    }
    let k = (reach + 0.5) / len;
    let hit = clip(
        chunks,
        ClipContext {
            from: eye,
            to: Vec3::new(eye.x + d.x * k, eye.y + d.y * k, eye.z + d.z * k),
            block_shape_type: BlockShapeType::Outline,
            fluid_pick_type: FluidPickType::SourceOnly,
        },
    );
    // agent_npc: годится любой источник той же жидкости на луче (в озере луч сперва
    // упирается в соседний источник)
    !hit.miss
        && (hit.block_pos == pos
            || chunks.get_block_state(hit.block_pos).zip(chunks.get_block_state(pos)).is_some_and(|(a, b)| {
                azalea_registry::builtin::BlockKind::from(a) == azalea_registry::builtin::BlockKind::from(b)
            }))
}

/// agent_npc: подойти ломать блок `target`: в радиусе `radius` от его центра, но не стоять на нём
/// и не над ним (иначе бот проваливается в сломанную клетку) и не рядом с лавой (у генератора
/// булыжника лава открыта — бот сгорал).
pub struct MineGoal {
    pub target: BlockPos,
    pub radius: f32,
    pub chunk_storage: Option<ChunkStorage>,
}
impl Debug for MineGoal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MineGoal").field("target", &self.target).field("radius", &self.radius).finish()
    }
}
impl MineGoal {
    fn near_lava(&self, n: BlockPos) -> bool {
        let Some(ch) = &self.chunk_storage else { return false };
        for dy in -1..=2 {
            for dx in -1..=1 {
                for dz in -1..=1 {
                    let p = BlockPos::new(n.x + dx, n.y + dy, n.z + dz);
                    if ch.get_block_state(p).is_some_and(|s| {
                        azalea_registry::builtin::BlockKind::from(s) == azalea_registry::builtin::BlockKind::Lava
                    }) {
                        return true;
                    }
                }
            }
        }
        false
    }
}
impl Goal for MineGoal {
    fn heuristic(&self, n: BlockPos) -> f32 {
        RadiusGoal { pos: self.target.center(), radius: self.radius }.heuristic(n)
    }
    fn success(&self, n: BlockPos) -> bool {
        if n.x == self.target.x && n.z == self.target.z && n.y >= self.target.y - 1 {
            return false; // в клетке, на ней или над ней
        }
        RadiusGoal { pos: self.target.center(), radius: self.radius }.success(n) && !self.near_lava(n)
    }
}
