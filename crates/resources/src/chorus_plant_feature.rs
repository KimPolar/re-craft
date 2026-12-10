//! Java 26.3 chorus-plant world-generation feature.
use anyhow::{Context, Result};
use native_core::random::DecorationRandom;

/// The generation region supplies active tags and applies flag-2 writes.
pub trait ChorusPlantWorld {
    type State;

    fn block(&mut self, position: [i32; 3]) -> Result<Self::State>;
    fn is_air(&mut self, state: &Self::State) -> Result<bool>;
    fn is_chorus(&mut self, state: &Self::State) -> Result<bool>;
    fn supports_chorus(&mut self, state: &Self::State) -> Result<bool>;
    fn write_plant(&mut self, position: [i32; 3], connections: ChorusConnections) -> Result<bool>;
    fn write_flower(&mut self, position: [i32; 3], age: u8) -> Result<bool>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChorusConnections {
    pub down: bool,
    pub up: bool,
    pub north: bool,
    pub east: bool,
    pub south: bool,
    pub west: bool,
}

const HORIZONTAL: [[i32; 3]; 4] = [[0, 0, -1], [1, 0, 0], [0, 0, 1], [-1, 0, 0]];
const DOWN: [i32; 3] = [0, -1, 0];
const UP: [i32; 3] = [0, 1, 0];

fn offset(position: [i32; 3], distance: [i32; 3]) -> [i32; 3] {
    std::array::from_fn(|axis| position[axis].wrapping_add(distance[axis]))
}

fn is_empty(world: &mut impl ChorusPlantWorld, position: [i32; 3]) -> Result<bool> {
    let state = world.block(position)?;
    world.is_air(&state)
}

fn neighbors_empty(
    world: &mut impl ChorusPlantWorld,
    position: [i32; 3],
    except: Option<usize>,
) -> Result<bool> {
    for (index, direction) in HORIZONTAL.into_iter().enumerate() {
        if Some(index) != except && !is_empty(world, offset(position, direction))? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn write_plant(world: &mut impl ChorusPlantWorld, position: [i32; 3]) -> Result<()> {
    // Java reads all six states before resolving any connection property.
    let below = world.block(offset(position, DOWN))?;
    let above = world.block(offset(position, UP))?;
    let north = world.block(offset(position, HORIZONTAL[0]))?;
    let east = world.block(offset(position, HORIZONTAL[1]))?;
    let south = world.block(offset(position, HORIZONTAL[2]))?;
    let west = world.block(offset(position, HORIZONTAL[3]))?;
    let connections = ChorusConnections {
        down: world.is_chorus(&below)? || world.supports_chorus(&below)?,
        up: world.is_chorus(&above)?,
        north: world.is_chorus(&north)?,
        east: world.is_chorus(&east)?,
        south: world.is_chorus(&south)?,
        west: world.is_chorus(&west)?,
    };
    world.write_plant(position, connections)?;
    Ok(())
}

fn grow(
    world: &mut impl ChorusPlantWorld,
    random: &mut DecorationRandom,
    base: [i32; 3],
    origin: [i32; 3],
    depth: u8,
) -> Result<()> {
    let height =
        random.next_int_bound(4).context("invalid chorus height")? + 1 + i32::from(depth == 0);
    for level in 1..=height {
        let pos = offset(base, [0, level, 0]);
        if !neighbors_empty(world, pos, None)? {
            return Ok(());
        }
        write_plant(world, pos)?;
        write_plant(world, offset(pos, DOWN))?;
    }
    let mut branched = false;
    if depth < 4 {
        let attempts = random
            .next_int_bound(4)
            .context("invalid chorus branches")?
            + i32::from(depth == 0);
        for _ in 0..attempts {
            let direction = random
                .next_int_bound(4)
                .context("invalid chorus direction")? as usize;
            let pos = offset(offset(base, [0, height, 0]), HORIZONTAL[direction]);
            if pos[0].wrapping_sub(origin[0]).wrapping_abs() >= 8
                || pos[2].wrapping_sub(origin[2]).wrapping_abs() >= 8
                || !is_empty(world, pos)?
                || !is_empty(world, offset(pos, DOWN))?
                || !neighbors_empty(world, pos, Some((direction + 2) % 4))?
            {
                continue;
            }
            branched = true;
            write_plant(world, pos)?;
            write_plant(world, offset(pos, HORIZONTAL[(direction + 2) % 4]))?;
            grow(world, random, pos, origin, depth + 1)?;
        }
    }
    if !branched {
        world.write_flower(offset(base, [0, height, 0]), 5)?;
    }
    Ok(())
}

/// Generate a chorus plant with the active support tag. Rejected writes do
/// not change Java's control flow; the world must expose their actual effects.
pub fn place_chorus_plant(
    world: &mut impl ChorusPlantWorld,
    random: &mut DecorationRandom,
    origin: [i32; 3],
) -> Result<bool> {
    if !is_empty(world, origin)? {
        return Ok(false);
    }
    let below = world.block(offset(origin, DOWN))?;
    if !world.supports_chorus(&below)? {
        return Ok(false);
    }
    write_plant(world, origin)?;
    grow(world, random, origin, origin, 0)?;
    Ok(true)
}
