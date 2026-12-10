//! Java 26.3 End platform generation during world decoration.
use anyhow::Result;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EndPlatformBlock {
    Air,
    Obsidian,
}

/// The caller must apply generation-region effects for flag-3 writes.
pub trait EndPlatformWorld {
    /// Match the block type, as Java's `BlockState.is(Block)` does.
    fn is_platform_block(&mut self, pos: [i32; 3], block: EndPlatformBlock) -> Result<bool>;
    fn write_platform_block(&mut self, pos: [i32; 3], block: EndPlatformBlock) -> Result<bool>;
}

/// World generation does not request block drops and consumes no random values.
pub fn place_end_platform(world: &mut impl EndPlatformWorld, origin: [i32; 3]) -> Result<bool> {
    for z in -2_i32..=2 {
        for x in -2_i32..=2 {
            for y in -1_i32..=2 {
                let pos = [
                    origin[0].wrapping_add(x),
                    origin[1].wrapping_add(y),
                    origin[2].wrapping_add(z),
                ];
                let block = if y == -1 {
                    EndPlatformBlock::Obsidian
                } else {
                    EndPlatformBlock::Air
                };
                if !world.is_platform_block(pos, block)? {
                    world.write_platform_block(pos, block)?;
                }
            }
        }
    }
    Ok(true)
}
