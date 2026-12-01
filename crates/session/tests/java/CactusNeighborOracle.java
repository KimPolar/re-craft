import java.nio.file.*;
import java.util.*;
import com.google.gson.*;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.resources.ResourceKey;
import net.minecraft.tags.*;
import net.minecraft.util.RandomSource;
import net.minecraft.world.flag.*;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.world.level.material.*;
import net.minecraft.world.level.redstone.*;

/** Exercises actual random-tick neighbor callbacks, not only the growth decision. */
public class CactusNeighborOracle {
    static final BlockPos CENTER = new BlockPos(8, 5, 8);
    static final Direction[] SIDES = {Direction.WEST, Direction.EAST, Direction.NORTH, Direction.SOUTH};

    static class World extends ServerLevel {
        Map<BlockPos, BlockState> blocks;
        RandomSource random;
        CollectingNeighborUpdater updater;
        JsonArray changes, ticks;
        Set<String> pending;
        int calls;

        World() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public RandomSource getRandom() { return random; }
        @Override public ResourceKey<Level> dimension() { return Level.OVERWORLD; }
        @Override public FeatureFlagSet enabledFeatures() { return FeatureFlags.DEFAULT_FLAGS; }
        @Override public BlockState getBlockState(BlockPos pos) { return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState()); }
        @Override public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }
        @Override public void neighborChanged(BlockPos pos, Block block, Orientation orientation) { updater.neighborChanged(pos, block, orientation); }
        @Override public void neighborChanged(BlockState state, BlockPos pos, Block block, Orientation orientation, boolean moving) { updater.neighborChanged(state, pos, block, orientation, moving); }
        @Override public void neighborShapeChanged(Direction dir, BlockPos target, BlockPos source, BlockState state, int flags, int depth) { updater.shapeUpdate(dir, state, target, source, flags, depth); }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            var old = getBlockState(pos);
            if (old == state) return false;
            blocks.put(pos.immutable(), state);
            var entry = new JsonArray();
            entry.add(pos.getX()); entry.add(pos.getY()); entry.add(pos.getZ());
            entry.add(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString());
            entry.add(state.is(Blocks.CACTUS) ? state.getValue(CactusBlock.AGE) : -1);
            entry.add(flags); changes.add(entry);
            if ((flags & 512) == 0) state.onPlace(this, pos, old, false);
            if ((flags & 1) != 0) updater.updateNeighborsAtExceptFromFacing(pos, old.getBlock(), null, null);
            if ((flags & 16) == 0 && depth > 0) {
                int next = flags & -34;
                old.updateIndirectNeighbourShapes(this, pos, next, depth - 1);
                state.updateNeighbourShapes(this, pos, next, depth - 1);
                state.updateIndirectNeighbourShapes(this, pos, next, depth - 1);
            }
            return true;
        }
        void schedule(String type, String id, BlockPos pos, int delay) {
            int order = calls++;
            if (!pending.add(type + ":" + pos.toShortString() + ":" + id)) return;
            var entry = new JsonArray();
            entry.add(type); entry.add(id); entry.add(pos.getX()); entry.add(pos.getY());
            entry.add(pos.getZ()); entry.add(delay); entry.add(order); ticks.add(entry);
        }
        @Override public void scheduleTick(BlockPos pos, Block block, int delay) {
            schedule("block", BuiltInRegistries.BLOCK.getKey(block).toString(), pos, delay);
        }
        @Override public void scheduleTick(BlockPos pos, Fluid fluid, int delay) {
            schedule("fluid", BuiltInRegistries.FLUID.getKey(fluid).toString(), pos, delay);
        }
    }

    static BlockState water(int level) {
        return Blocks.WATER.defaultBlockState().setValue(LiquidBlock.LEVEL, level);
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var rows = new JsonArray();
        for (int tags = 0; tags < 2; tags++) {
            List<Holder<Block>> drag = tags == 1
                ? List.of(Blocks.SAND.builtInRegistryHolder(), Blocks.CACTUS.builtInRegistryHolder(),
                    Blocks.WATER.builtInRegistryHolder())
                : List.of();
            BuiltInRegistries.BLOCK.prepareTagReload(new TagLoader.LoadResult<>(Registries.BLOCK, Map.of(
                BlockTags.SUPPORTS_CACTUS, List.of(Blocks.SAND.builtInRegistryHolder()),
                BlockTags.SUPPORT_OVERRIDE_CACTUS_FLOWER, List.of(Blocks.CACTUS.builtInRegistryHolder()),
                BlockTags.ENABLES_BUBBLE_COLUMN_DRAG_DOWN, drag,
                BlockTags.ENABLES_BUBBLE_COLUMN_PUSH_UP, List.of()))).apply();
            BuiltInRegistries.FLUID.prepareTagReload(new TagLoader.LoadResult<>(Registries.FLUID, Map.of(
                FluidTags.LAVA, List.of(Fluids.LAVA.builtInRegistryHolder(), Fluids.FLOWING_LAVA.builtInRegistryHolder()),
                FluidTags.BUBBLE_COLUMN_CAN_OCCUPY, List.of(Fluids.WATER.builtInRegistryHolder())))).apply();
            for (int age : new int[] {0, 8, 15})
            for (int level = 0; level < 16; level++)
            for (int pattern = 0; pattern < 4; pattern++)
            for (long seed : new long[] {-17, 4096}) {
                world.blocks = new HashMap<>(); world.random = new LegacyRandomSource(seed);
                world.updater = new CollectingNeighborUpdater(world, 100000);
                world.changes = new JsonArray(); world.ticks = new JsonArray();
                world.pending = new HashSet<>(); world.calls = 0;
                var cactus = Blocks.CACTUS.defaultBlockState().setValue(CactusBlock.AGE, age);
                world.blocks.put(CENTER, cactus);
                world.blocks.put(CENTER.below(), Blocks.SAND.defaultBlockState());
                for (int i = 0; i < SIDES.length; i++) {
                    boolean lower = pattern == 1 || (pattern == 3 && i % 2 == 0);
                    boolean upper = pattern == 2 || (pattern == 3 && i % 2 != 0);
                    if (lower) world.blocks.put(CENTER.relative(SIDES[i]), water(level));
                    if (upper) world.blocks.put(CENTER.above().relative(SIDES[i]), water(level));
                }
                cactus.randomTick(world, CENTER, world.random);
                var row = new JsonObject();
                row.addProperty("tags", tags); row.addProperty("age", age);
                row.addProperty("level", level); row.addProperty("pattern", pattern);
                row.addProperty("seed", seed); row.add("changes", world.changes);
                row.add("ticks", world.ticks); row.addProperty("calls", world.calls);
                row.addProperty("next", world.random.nextInt()); rows.add(row);
            }
        }
        Files.writeString(Path.of(args[0]), rows.toString());
    }
}
