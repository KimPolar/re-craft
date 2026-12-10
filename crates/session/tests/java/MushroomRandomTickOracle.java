import java.util.ArrayList;
import java.util.List;
import java.util.function.BiConsumer;
import java.util.function.Predicate;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.blockscan.BlockMatcher;
import net.minecraft.world.level.blockscan.BlockStateConsumer;

public class MushroomRandomTickOracle {
    private static final BlockPos POSITION = new BlockPos(8, 8, 8);

    private static String coords(BlockPos pos) {
        return pos.getX() + "," + pos.getY() + "," + pos.getZ();
    }

    private static final class World extends ServerLevel {
        BlockState mushroom;
        int mode;
        int count;
        List<String> reads;
        BlockPos placed;

        World() {
            super(null, null, null, null, null, null, false, 0, List.of(), false);
        }

        @Override
        public BlockMatcher findBlocksIn(BlockPos from, BlockPos to) {
            if (!from.equals(POSITION.offset(-4, -1, -4))
                    || !to.equals(POSITION.offset(4, 1, 4))) {
                throw new AssertionError("unexpected mushroom density bounds");
            }
            reads.add("C");
            return new BlockMatcher(this) {
                @Override public boolean atLeastMatched(int limit) {
                    var other = mushroom.is(Blocks.BROWN_MUSHROOM)
                        ? Blocks.RED_MUSHROOM.defaultBlockState() : Blocks.BROWN_MUSHROOM.defaultBlockState();
                    if (limit != 5 || !statePredicate.test(mushroom) || statePredicate.test(other)) {
                        throw new AssertionError("unexpected mushroom density filter");
                    }
                    return count >= limit;
                }
                @Override protected boolean anyMatched(Predicate<BlockState> predicate) {
                    throw new AssertionError("unexpected density query");
                }
                @Override public void forEach(BiConsumer<BlockPos, BlockState> action) {
                    throw new AssertionError("unexpected density iteration");
                }
                @Override public boolean forEachUntil(BlockStateConsumer action) {
                    throw new AssertionError("unexpected density iteration");
                }
            };
        }

        @Override public boolean isEmptyBlock(BlockPos pos) {
            reads.add("E" + coords(pos));
            return mode != 1 && (mode != 4
                || Math.floorMod(pos.getX() * 3 + pos.getY() * 5 + pos.getZ() * 7, 4) != 0);
        }

        @Override public BlockState getBlockState(BlockPos pos) {
            reads.add("S" + coords(pos));
            boolean supported = mode != 3 && (mode != 4
                || Math.floorMod(pos.getX() + pos.getY() + pos.getZ(), 4) != 0);
            return supported ? Blocks.STONE.defaultBlockState() : Blocks.AIR.defaultBlockState();
        }

        @Override public int getRawBrightness(BlockPos pos, int subtract) {
            if (subtract != 0) throw new AssertionError("unexpected brightness subtraction");
            reads.add("L" + coords(pos));
            return mode == 2 ? 13 : 0;
        }

        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            if (flags != 2 || state != mushroom || placed != null) {
                throw new AssertionError("unexpected mushroom placement");
            }
            placed = pos.immutable();
            return true;
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var world = (World) ((sun.misc.Unsafe) field.get(null)).allocateInstance(World.class);
        for (var mushroom : List.of(Blocks.BROWN_MUSHROOM.defaultBlockState(),
                Blocks.RED_MUSHROOM.defaultBlockState())) {
            world.mushroom = mushroom;
            for (int mode = 0; mode < 5; mode++) {
                world.mode = mode;
                for (int count : new int[] {0, 4, 5}) {
                    world.count = count;
                    for (long sample = 0; sample < 256; sample++) {
                        long seed = sample * 1_000_003L - 17;
                        var random = RandomSource.create(seed);
                        world.reads = new ArrayList<>();
                        world.placed = null;
                        mushroom.randomTick(world, POSITION, random);
                        System.out.printf("M %s %d %d %d %s %s %d%n",
                            mushroom.is(Blocks.BROWN_MUSHROOM) ? "brown" : "red", mode, count, seed,
                            world.reads.isEmpty() ? "-" : String.join(";", world.reads),
                            world.placed == null ? "-" : coords(world.placed), random.nextInt());
                    }
                }
            }
        }
    }
}
