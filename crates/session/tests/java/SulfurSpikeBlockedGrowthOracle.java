import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.SpeleothemBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.SpeleothemThickness;

/** Exercise actual random ticks where growth is blocked after the support check. */
public class SulfurSpikeBlockedGrowthOracle {
    static class World extends ServerLevel {
        BlockState root, below, second;
        World() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public int getMinY() { return -32; }
        @Override public int getHeight() { return 64; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return switch (pos.getY()) {
                case 1 -> Blocks.SULFUR.defaultBlockState();
                case 0 -> root;
                case -1 -> below;
                case -2 -> second;
                default -> Blocks.STONE.defaultBlockState();
            };
        }
        @Override public boolean setBlockAndUpdate(BlockPos pos, BlockState state) {
            throw new AssertionError("unexpected growth at " + pos);
        }
    }

    static BlockState tip(net.minecraft.world.level.block.Block block, Direction direction,
                          SpeleothemThickness thickness, boolean wet) {
        return block.defaultBlockState()
                .setValue(SpeleothemBlock.TIP_DIRECTION, direction)
                .setValue(SpeleothemBlock.THICKNESS, thickness)
                .setValue(SpeleothemBlock.WATERLOGGED, wet);
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", java.util.Collection.class);
        bind.setAccessible(true);
        bind.invoke(Blocks.SULFUR_SPIKE.builtInRegistryHolder(), List.of(BlockTags.SPELEOTHEMS));
        var candidates = List.of(
                Blocks.AIR.defaultBlockState(), Blocks.STONE.defaultBlockState(),
                Blocks.WATER.defaultBlockState(), Blocks.LAVA.defaultBlockState(),
                tip(Blocks.SULFUR_SPIKE, Direction.UP, SpeleothemThickness.TIP, false),
                tip(Blocks.SULFUR_SPIKE, Direction.UP, SpeleothemThickness.TIP, true),
                tip(Blocks.SULFUR_SPIKE, Direction.DOWN, SpeleothemThickness.TIP, false),
                tip(Blocks.SULFUR_SPIKE, Direction.DOWN, SpeleothemThickness.TIP, true),
                tip(Blocks.SULFUR_SPIKE, Direction.DOWN, SpeleothemThickness.MIDDLE, false),
                tip(Blocks.POINTED_DRIPSTONE, Direction.UP, SpeleothemThickness.TIP, false),
                tip(Blocks.POINTED_DRIPSTONE, Direction.DOWN, SpeleothemThickness.TIP, false),
                tip(Blocks.POINTED_DRIPSTONE, Direction.DOWN, SpeleothemThickness.TIP, true));
        var seeds = new java.util.ArrayList<Long>();
        for (long index = 0; seeds.size() < 24; index++) {
            long seed = index * 1000003L;
            if (RandomSource.create(seed).nextFloat() < 0.011377778f) seeds.add(seed);
        }
        var world = (World) unsafe.allocateInstance(World.class);
        for (boolean pointedTagged : new boolean[] { false, true }) {
            bind.invoke(Blocks.POINTED_DRIPSTONE.builtInRegistryHolder(),
                    pointedTagged ? List.of(BlockTags.SPELEOTHEMS) : List.of());
            for (var thickness : SpeleothemThickness.values()) {
                for (boolean wet : new boolean[] { false, true }) {
                    world.root = tip(Blocks.SULFUR_SPIKE, Direction.DOWN, thickness, wet);
                    for (int candidate = 0; candidate < candidates.size(); candidate++) {
                        // These dry-tip cases can actually grow and remain unsupported.
                        if (thickness == SpeleothemThickness.TIP && !wet
                                && (candidate == 0 || candidate == 4)) continue;
                        for (boolean airBelow : new boolean[] { false, true }) {
                            if (thickness != SpeleothemThickness.TIP && airBelow
                                    && (candidate == 6 || (candidate == 10 && pointedTagged))) continue;
                            world.below = candidates.get(candidate);
                            world.second = airBelow ? Blocks.AIR.defaultBlockState() : Blocks.STONE.defaultBlockState();
                            for (long seed : seeds) {
                                var random = RandomSource.create(seed);
                                world.root.randomTick(world, BlockPos.ZERO, random);
                                output.println("TICK\t" + thickness.getSerializedName() + "\t" + wet
                                        + "\t" + candidate + "\t" + pointedTagged + "\t" + airBelow
                                        + "\t" + seed + "\t" + random.nextInt());
                            }
                        }
                    }
                }
            }
        }
    }
}
