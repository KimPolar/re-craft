import java.util.ArrayList;
import java.util.Collection;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.FluidTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.CactusBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.SupportType;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.Fluids;
import net.minecraft.world.level.redstone.Orientation;

public class CactusRandomTickOracle {
    private static final BlockPos POSITION = BlockPos.ZERO;

    private static final class World extends ServerLevel {
        int height;
        BlockState cactus;
        BlockState above;
        BlockState side;
        BlockState head;
        List<Integer> reads;
        List<String> writes;
        int neighbors;

        World() {
            super(null, null, null, null, null, null, false, 0, List.of(), false);
        }

        @Override
        public BlockState getBlockState(BlockPos position) {
            int x = position.getX(), y = position.getY(), z = position.getZ();
            if (x == 0 && z == 0) {
                if (y == 1 || y < 0) reads.add(y);
                if (y == 1) return above;
                if (y == 0) return cactus;
                if (y == 2) return head;
                if (y < 0 && y > -height) return Blocks.CACTUS.defaultBlockState();
                if (y < 0) return Blocks.SAND.defaultBlockState();
            }
            if (y == 1 && x == 0 && z == -1) return side;
            if (y == 1 && Math.abs(x) + Math.abs(z) == 1) return Blocks.AIR.defaultBlockState();
            throw new AssertionError("unexpected cactus read: " + position);
        }

        @Override
        public FluidState getFluidState(BlockPos position) {
            return getBlockState(position).getFluidState();
        }

        @Override
        public boolean setBlock(BlockPos position, BlockState state, int flags, int depth) {
            if (position.getX() != 0 || position.getZ() != 0) {
                throw new AssertionError("unexpected cactus write: " + position);
            }
            String name = BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString();
            String age = state.is(Blocks.CACTUS) ? state.getValue(CactusBlock.AGE).toString() : "-";
            writes.add(position.getY() + ":" + name + ":" + age + ":" + flags);
            return true;
        }

        @Override
        public void neighborChanged(BlockState state, BlockPos position, Block block,
                                    Orientation orientation, boolean moving) {
            neighbors++;
        }
    }

    private static String joined(List<?> values) {
        return values.isEmpty() ? "-" : String.join(",", values.stream().map(Object::toString).toList());
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        bind.invoke(BuiltInRegistries.FLUID.wrapAsHolder(Fluids.LAVA), List.of(FluidTags.LAVA));
        bind.invoke(BuiltInRegistries.FLUID.wrapAsHolder(Fluids.FLOWING_LAVA), List.of(FluidTags.LAVA));
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        BlockState[] targets = {
            Blocks.AIR.defaultBlockState(), Blocks.CAVE_AIR.defaultBlockState(),
            Blocks.VOID_AIR.defaultBlockState(), Blocks.STONE.defaultBlockState(),
            Blocks.WATER.defaultBlockState()
        };
        BlockState[] sides = {
            Blocks.AIR.defaultBlockState(), Blocks.STONE.defaultBlockState(),
            Blocks.LAVA.defaultBlockState()
        };
        BlockState[] heads = {Blocks.AIR.defaultBlockState(), Blocks.WATER.defaultBlockState()};
        for (int age = 0; age <= 15; age++) {
            var cactus = Blocks.CACTUS.defaultBlockState().setValue(CactusBlock.AGE, age);
            for (int height = 1; height <= 5; height++) {
                for (int target = 0; target < targets.length; target++) {
                    for (int side = 0; side < sides.length; side++) {
                        for (int head = 0; head < heads.length; head++) {
                            for (long seed : new long[] {-17, 0, 4096, 1_000_003}) {
                                world.height = height;
                                world.cactus = cactus;
                                world.above = targets[target];
                                world.side = sides[side];
                                world.head = heads[head];
                                world.reads = new ArrayList<>();
                                world.writes = new ArrayList<>();
                                world.neighbors = 0;
                                var random = RandomSource.create(seed);
                                cactus.randomTick(world, POSITION, random);
                                System.out.printf("C %d %d %d %d %d %d %s %s %d %d%n",
                                    age, height, target, side, head, seed, joined(world.reads),
                                    joined(world.writes), world.neighbors, random.nextInt());
                            }
                        }
                    }
                }
            }
        }
        for (var block : List.of(Blocks.AIR, Blocks.CAVE_AIR, Blocks.VOID_AIR, Blocks.WATER,
                Blocks.LAVA, Blocks.STONE, Blocks.SAND, Blocks.RED_SAND, Blocks.GRAVEL,
                Blocks.GLASS, Blocks.CACTUS, Blocks.CACTUS_FLOWER, Blocks.SUGAR_CANE,
                Blocks.SHORT_GRASS, Blocks.FERN, Blocks.DEAD_BUSH, Blocks.DIRT,
                Blocks.GRASS_BLOCK)) {
            var state = block.defaultBlockState();
            System.out.printf("B %s %s %s %s%n", BuiltInRegistries.BLOCK.getKey(block),
                state.isSolid(), state.liquid(),
                state.isFaceSturdy(world, POSITION, Direction.UP, SupportType.CENTER));
        }
    }
}
