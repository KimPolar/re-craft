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

public class SugarCaneWaterNeighborOracle {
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
        @Override public void neighborShapeChanged(Direction dir, BlockPos target, BlockPos source, BlockState state, int flags, int depth) { updater.shapeUpdate(dir, state, target, source, flags, depth); }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            var old = getBlockState(pos);
            if (old == state) return false;
            blocks.put(pos.immutable(), state);
            var entry = new JsonArray();
            entry.add(pos.getX()); entry.add(pos.getY()); entry.add(pos.getZ());
            entry.add(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString());
            entry.add(state.is(Blocks.SUGAR_CANE) ? state.getValue(SugarCaneBlock.AGE) : -1);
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
        for (int tags = 0; tags < 5; tags++) {
            List<Holder<Block>> drag = tags == 1 || tags == 3
                ? List.of(Blocks.SAND.builtInRegistryHolder(), Blocks.STONE.builtInRegistryHolder(),
                    Blocks.SUGAR_CANE.builtInRegistryHolder(), Blocks.WATER.builtInRegistryHolder())
                : tags == 2 ? List.of(Blocks.AIR.builtInRegistryHolder()) : List.<Holder<Block>>of();
            BuiltInRegistries.BLOCK.prepareTagReload(new TagLoader.LoadResult<>(Registries.BLOCK, Map.of(
                BlockTags.SUPPORTS_SUGAR_CANE, List.of(Blocks.SAND.builtInRegistryHolder()),
                BlockTags.SUPPORTS_SUGAR_CANE_ADJACENTLY, List.of(),
                BlockTags.ENABLES_BUBBLE_COLUMN_DRAG_DOWN, drag,
                BlockTags.ENABLES_BUBBLE_COLUMN_PUSH_UP, List.of()))).apply();
            BuiltInRegistries.FLUID.prepareTagReload(new TagLoader.LoadResult<>(Registries.FLUID, Map.of(
                FluidTags.SUPPORTS_SUGAR_CANE_ADJACENTLY, List.of(Fluids.WATER.builtInRegistryHolder(), Fluids.FLOWING_WATER.builtInRegistryHolder()),
                FluidTags.LAVA, tags == 4
                    ? List.of(Fluids.LAVA.builtInRegistryHolder(), Fluids.FLOWING_LAVA.builtInRegistryHolder(), Fluids.FLOWING_WATER.builtInRegistryHolder())
                    : List.of(Fluids.LAVA.builtInRegistryHolder(), Fluids.FLOWING_LAVA.builtInRegistryHolder()),
                FluidTags.BUBBLE_COLUMN_CAN_OCCUPY, tags == 3 ? List.of() : List.of(Fluids.WATER.builtInRegistryHolder())))).apply();
            for (int age : new int[] {0, 15})
            for (int level = 0; level < 16; level++)
            for (int pattern = 0; pattern < 5; pattern++) {
                world.blocks = new HashMap<>(); world.random = new LegacyRandomSource(-17L);
                world.updater = new CollectingNeighborUpdater(world, 100000);
                world.changes = new JsonArray(); world.ticks = new JsonArray();
                world.pending = new HashSet<>(); world.calls = 0;
                var cane = Blocks.SUGAR_CANE.defaultBlockState().setValue(SugarCaneBlock.AGE, age);
                world.blocks.put(CENTER, cane);
                world.blocks.put(CENTER.below(), Blocks.SAND.defaultBlockState());
                world.blocks.put(CENTER.below().north(), water(0));
                for (int i = 0; i < SIDES.length; i++) {
                    var lower = switch (pattern) {
                        case 0 -> water(level);
                        case 1 -> Blocks.STONE.defaultBlockState();
                        case 2 -> water(i % 2 == 0 ? 0 : level);
                        case 3 -> i % 2 == 0 ? Blocks.SAND.defaultBlockState() : water(level);
                        default -> i == 1 ? water(level) : Blocks.AIR.defaultBlockState();
                    };
                    var upper = switch (pattern) {
                        case 0 -> Blocks.AIR.defaultBlockState();
                        case 1 -> water(level);
                        case 2 -> water(i % 2 == 0 ? level : 0);
                        case 3 -> i % 2 == 0 ? water(level) : Blocks.GRAVEL.defaultBlockState();
                        default -> i == 0 ? water(level) : Blocks.AIR.defaultBlockState();
                    };
                    world.blocks.put(CENTER.relative(SIDES[i]), lower);
                    world.blocks.put(CENTER.above().relative(SIDES[i]), upper);
                }
                if (pattern == 4) world.blocks.put(CENTER.above(2), water(level));
                cane.randomTick(world, CENTER, world.random);
                var row = new JsonObject();
                row.addProperty("tags", tags); row.addProperty("age", age);
                row.addProperty("level", level); row.addProperty("pattern", pattern);
                row.add("changes", world.changes); row.add("ticks", world.ticks);
                row.addProperty("calls", world.calls); row.addProperty("next", world.random.nextInt());
                rows.add(row);
            }
        }
        Files.writeString(Path.of(args[0]), rows.toString());
    }
}
