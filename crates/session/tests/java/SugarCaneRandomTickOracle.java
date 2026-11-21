import java.util.ArrayList;
import java.util.List;
import java.lang.reflect.Proxy;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.SugarCaneBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.ScheduledTickAccess;

public class SugarCaneRandomTickOracle {
    private static final BlockPos POSITION = BlockPos.ZERO;

    private static final class World extends ServerLevel {
        int height;
        BlockState above;
        List<Integer> reads;
        List<String> writes;

        World() {
            super(null, null, null, null, null, null, false, 0, List.of(), false);
        }

        @Override
        public BlockState getBlockState(BlockPos position) {
            if (position.getX() != 0 || position.getZ() != 0 || position.getY() == 0) {
                throw new AssertionError("unexpected sugar cane read: " + position);
            }
            reads.add(position.getY());
            if (position.getY() == 1) return above;
            if (position.getY() < 0 && position.getY() > -height) {
                return Blocks.SUGAR_CANE.defaultBlockState();
            }
            return Blocks.STONE.defaultBlockState();
        }

        @Override
        public boolean setBlock(BlockPos position, BlockState state, int flags, int depth) {
            if (position.getX() != 0 || position.getZ() != 0 || !state.is(Blocks.SUGAR_CANE)) {
                throw new AssertionError("unexpected sugar cane write");
            }
            writes.add(position.getY() + ":" + state.getValue(SugarCaneBlock.AGE) + ":" + flags);
            return true;
        }
    }

    private static String joined(List<?> values) {
        if (values.isEmpty()) return "-";
        return String.join(",", values.stream().map(Object::toString).toList());
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        BlockState[] targets = {
            Blocks.AIR.defaultBlockState(), Blocks.CAVE_AIR.defaultBlockState(),
            Blocks.VOID_AIR.defaultBlockState(), Blocks.STONE.defaultBlockState(),
            Blocks.WATER.defaultBlockState()
        };
        for (int age = 0; age <= 15; age++) {
            var cane = Blocks.SUGAR_CANE.defaultBlockState().setValue(SugarCaneBlock.AGE, age);
            for (int height = 1; height <= 5; height++) {
                for (int kind = 0; kind < targets.length; kind++) {
                    for (long seed : new long[] {-17, 1_000_003}) {
                        world.height = height;
                        world.above = targets[kind];
                        world.reads = new ArrayList<>();
                        world.writes = new ArrayList<>();
                        var random = RandomSource.create(seed);
                        cane.randomTick(world, POSITION, random);
                        System.out.printf("S %d %d %d %d %s %s %d%n", age, height, kind, seed,
                            joined(world.reads), joined(world.writes), random.nextInt());
                    }
                }
            }
        }
        var schedules = new ArrayList<String>();
        var ticks = (ScheduledTickAccess) Proxy.newProxyInstance(
            ScheduledTickAccess.class.getClassLoader(), new Class<?>[] {ScheduledTickAccess.class},
            (proxy, method, arguments) -> {
                if (!method.getName().equals("scheduleTick") || arguments.length != 3) {
                    throw new AssertionError("unexpected scheduled tick method " + method);
                }
                var position = (BlockPos) arguments[0];
                var block = (Block) arguments[1];
                schedules.add(BuiltInRegistries.BLOCK.getKey(block).toString() + ":" + position.getY() + ":" + arguments[2]);
                return null;
            });
        for (var block : List.of(Blocks.SAND, Blocks.RED_SAND, Blocks.GRAVEL)) {
            schedules.clear();
            var state = block.defaultBlockState();
            var random = RandomSource.create(-17);
            var updated = state.updateShape(world, ticks, POSITION.below(), Direction.UP,
                POSITION, Blocks.SUGAR_CANE.defaultBlockState(), random);
            System.out.printf("E %s %s %s %d%n", BuiltInRegistries.BLOCK.getKey(block),
                joined(schedules), updated == state, random.nextInt());
        }
    }
}
