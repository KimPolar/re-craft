import java.util.*;
import com.google.gson.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.*;
import net.minecraft.util.RandomSource;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.flag.*;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.DoubleBlockHalf;
import net.minecraft.world.level.gameevent.GameEvent;
import net.minecraft.world.level.material.*;
import net.minecraft.world.level.redstone.*;
import net.minecraft.world.phys.Vec3;

/** Real Java shape callbacks and Level.destroyBlock on an isolated world. */
public class SeagrassCascadeOracle {
    static final BlockPos PLANT = new BlockPos(8, 10, 8);

    static class World extends ServerLevel {
        Map<BlockPos, BlockState> blocks;
        RandomSource random;
        CollectingNeighborUpdater updater;
        EnvironmentAttributeSystem attributes;
        Set<String> pending;
        JsonArray fluidTicks;
        int drops, events;
        World() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public RandomSource getRandom() { return random; }
        @Override public ResourceKey<Level> dimension() { return Level.OVERWORLD; }
        @Override public FeatureFlagSet enabledFeatures() { return FeatureFlags.DEFAULT_FLAGS; }
        @Override public EnvironmentAttributeSystem environmentAttributes() { return attributes; }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 32; }
        @Override public BlockState getBlockState(BlockPos pos) { return blocks.getOrDefault(pos, Blocks.STONE.defaultBlockState()); }
        @Override public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }
        @Override public void neighborChanged(BlockPos pos, Block block, Orientation orientation) { updater.neighborChanged(pos, block, orientation); }
        @Override public void neighborShapeChanged(Direction direction, BlockPos target, BlockPos source, BlockState state, int flags, int depth) { updater.shapeUpdate(direction, state, target, source, flags, depth); }
        @Override public boolean destroyBlock(BlockPos pos, boolean drop, Entity entity, int depth) {
            if (drop) drops++;
            // Loot is checked separately against the real Java loot tables.
            return super.destroyBlock(pos, false, entity, depth);
        }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            var old = getBlockState(pos);
            if (old == state) return false;
            blocks.put(pos.immutable(), state);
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
        @Override public void scheduleTick(BlockPos pos, Block block, int delay) { }
        @Override public void scheduleTick(BlockPos pos, Fluid fluid, int delay) {
            String key = BuiltInRegistries.FLUID.getKey(fluid) + ":" + pos.toShortString();
            if (!pending.add(key)) return;
            var row = new JsonArray(); row.add(pos.getX()); row.add(pos.getY()); row.add(pos.getZ()); row.add(delay);
            row.add(BuiltInRegistries.FLUID.getKey(fluid).toString()); fluidTicks.add(row);
        }
        @Override public void levelEvent(Entity source, int id, BlockPos pos, int data) { }
        @Override public void gameEvent(Holder<GameEvent> event, Vec3 pos, GameEvent.Context context) { events++; }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        BuiltInRegistries.BLOCK.prepareTagReload(new TagLoader.LoadResult<>(Registries.BLOCK,
            Map.of(BlockTags.CANNOT_SUPPORT_SEAGRASS, List.of(),
                BlockTags.ENABLES_BUBBLE_COLUMN_DRAG_DOWN, List.of(),
                BlockTags.ENABLES_BUBBLE_COLUMN_PUSH_UP, List.of()))).apply();
        BuiltInRegistries.FLUID.prepareTagReload(new TagLoader.LoadResult<>(Registries.FLUID,
            Map.of(FluidTags.WATER, List.of(Fluids.WATER.builtInRegistryHolder(), Fluids.FLOWING_WATER.builtInRegistryHolder()),
                FluidTags.LAVA, List.of(Fluids.LAVA.builtInRegistryHolder(), Fluids.FLOWING_LAVA.builtInRegistryHolder()),
                FluidTags.BUBBLE_COLUMN_CAN_OCCUPY, List.of(Fluids.WATER.builtInRegistryHolder())))).apply();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); field.setAccessible(true);
        var world = (World) ((sun.misc.Unsafe) field.get(null)).allocateInstance(World.class);
        world.attributes = EnvironmentAttributeSystem.builder().build();
        out.println("BEGIN_RESULT");
        for (boolean tall : new boolean[] {false, true}) {
            world.blocks = new HashMap<>(); world.random = RandomSource.create(42);
            world.updater = new CollectingNeighborUpdater(world, 100000);
            world.pending = new HashSet<>(); world.fluidTicks = new JsonArray(); world.drops = 0; world.events = 0;
            world.blocks.put(PLANT, tall
                ? Blocks.TALL_SEAGRASS.defaultBlockState().setValue(DoublePlantBlock.HALF, DoubleBlockHalf.LOWER)
                : Blocks.SEAGRASS.defaultBlockState());
            if (tall) world.blocks.put(PLANT.above(), Blocks.TALL_SEAGRASS.defaultBlockState().setValue(DoublePlantBlock.HALF, DoubleBlockHalf.UPPER));
            world.setBlock(PLANT.below(), Blocks.AIR.defaultBlockState(), 3, 512);
            var row = new JsonObject(); row.addProperty("tall", tall);
            var states = new JsonArray();
            for (var pos : List.of(PLANT.below(), PLANT, PLANT.above())) states.add(BuiltInRegistries.BLOCK.getKey(world.getBlockState(pos).getBlock()).toString());
            row.add("states", states); row.add("fluidTicks", world.fluidTicks);
            row.addProperty("drops", world.drops); row.addProperty("events", world.events);
            out.println(row);
        }
        out.println("END_RESULT");
    }
}
