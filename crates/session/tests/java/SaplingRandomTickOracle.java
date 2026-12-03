import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.world.level.block.SaplingBlock;
import net.minecraft.world.level.block.state.BlockState;

/** Compare the vanilla random-tick decision before tree generation begins. */
public class SaplingRandomTickOracle {
    private static final BlockPos POSITION = BlockPos.ZERO;

    private static final class TreeRequested extends RuntimeException {}

    private static final class World extends ServerLevel {
        int brightness;
        int reads;
        int writes;
        int treeRequests;
        BlockState original;

        World() {
            super(null, null, null, null, null, null, false, 0, List.of(), false);
        }

        @Override
        public int getMaxLocalRawBrightness(BlockPos position) {
            if (!position.equals(POSITION.above())) throw new AssertionError("wrong light position");
            reads++;
            return brightness;
        }

        @Override
        public boolean setBlock(BlockPos position, BlockState state, int flags, int depth) {
            if (!position.equals(POSITION) || !state.is(original.getBlock())
                    || state.getValue(SaplingBlock.STAGE) != 1 || flags != 260 || depth != 512)
                throw new AssertionError("unexpected sapling stage write");
            writes++;
            return true;
        }

        @Override
        public ServerChunkCache getChunkSource() {
            treeRequests++;
            throw new TreeRequested();
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        for (var name : List.of("oak", "spruce", "birch", "jungle", "acacia", "cherry",
                "dark_oak", "pale_oak", "poplar")) {
            var id = Identifier.parse("minecraft:" + name + "_sapling");
            var block = BuiltInRegistries.BLOCK.getValue(id);
            if (!(block instanceof SaplingBlock)) throw new AssertionError("not a sapling: " + id);
            for (int stage = 0; stage <= 1; stage++) {
                var state = block.defaultBlockState().setValue(SaplingBlock.STAGE, stage);
                for (int light : new int[] {0, 8, 9, 15}) {
                    for (long sample = 0; sample < 128; sample++) {
                        long seed = sample * 1_000_003L - 17L;
                        var random = RandomSource.create(seed);
                        world.original = state;
                        world.brightness = light;
                        world.reads = world.writes = world.treeRequests = 0;
                        try {
                            state.randomTick(world, POSITION, random);
                        } catch (TreeRequested expected) {
                            if (stage != 1) throw expected;
                        }
                        if (world.reads != 1 || world.writes > 1 || world.treeRequests > 1
                                || (world.writes != 0 && world.treeRequests != 0))
                            throw new AssertionError("unexpected sapling callbacks");
                        var action = world.writes == 1 ? "advance"
                                : world.treeRequests == 1 ? "grow" : "none";
                        System.out.printf("S %s %d %d %d %s %d %d%n", id, stage, light, seed,
                                action, world.reads, random.nextInt());
                    }
                }
            }
        }
    }
}
