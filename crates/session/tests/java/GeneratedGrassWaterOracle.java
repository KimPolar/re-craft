import java.lang.reflect.Field;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.*;
import net.minecraft.util.RandomSource;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.flag.*;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.gamerules.GameRules;
import net.minecraft.world.level.lighting.LightEngine;
import net.minecraft.world.level.material.*;
import net.minecraft.world.level.redstone.*;
import net.minecraft.world.ticks.*;

/** Exercise Java's water tick while recording its before-destruction callback.
 * Loot and random streams are compared separately with LadderDropLootOracle. */
public class GeneratedGrassWaterOracle {
    static final BlockPos POS = new BlockPos(8, 8, 8);
    static final Map<BlockPos, BlockState> blocks = new HashMap<>();
    static final List<BlockPos> checks = new ArrayList<>();
    static LevelTicks<Block> blockAccess;
    static LevelTicks<Fluid> fluidAccess;
    static CollectingNeighborUpdater updater;
    static GameRules rules;
    static EnvironmentAttributeSystem attributes;
    static RandomSource random;
    static long counter;

    static class SpyWater extends WaterFluid.Source {
        int drops;
        @Override protected FluidState getNewLiquid(ServerLevel level, BlockPos pos, BlockState state) {
            try {
                var method = FlowingFluid.class.getDeclaredMethod("getNewLiquid", ServerLevel.class, BlockPos.class, BlockState.class);
                method.setAccessible(true);
                return (FluidState) method.invoke(Fluids.WATER, level, pos, state);
            } catch (ReflectiveOperationException error) { throw new AssertionError(error); }
        }
        @Override protected void beforeDestroyingBlock(LevelAccessor level, BlockPos pos, BlockState state) {
            if (!state.is(Blocks.SHORT_GRASS) || get(pos) != state) throw new AssertionError("unexpected drop callback");
            drops++;
        }
    }
    static BlockState get(BlockPos pos) { return blocks.getOrDefault(pos, Blocks.STONE.defaultBlockState()); }
    static class FakeLevel extends ServerLevel {
        FakeLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public BlockState getBlockState(BlockPos pos) { return get(pos); }
        @Override public FluidState getFluidState(BlockPos pos) { return get(pos).getFluidState(); }
        @Override public RandomSource getRandom() { return random; }
        @Override public GameRules getGameRules() { return rules; }
        @Override public FeatureFlagSet enabledFeatures() { return FeatureFlags.DEFAULT_FLAGS; }
        @Override public EnvironmentAttributeSystem environmentAttributes() { return attributes; }
        @Override public LevelTicks<Block> getBlockTicks() { return blockAccess; }
        @Override public LevelTicks<Fluid> getFluidTicks() { return fluidAccess; }
        @Override public long getGameTime() { return 100; }
        @Override public long nextSubTickCount() { return counter++; }
        @Override public void neighborChanged(BlockPos p, Block block, Orientation orientation) { updater.neighborChanged(p, block, orientation); }
        @Override public void neighborShapeChanged(Direction dir, BlockPos target, BlockPos source, BlockState state, int flags, int depth) { updater.shapeUpdate(dir, state, target, source, flags, depth); }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            var old = get(pos);
            if (old == state) return false;
            blocks.put(pos.immutable(), state);
            if (LightEngine.hasDifferentLightProperties(old, state)) checks.add(pos.immutable());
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
    }
    static void set(Object object, String name, Object value) throws Exception {
        for (Class<?> type = object.getClass(); type != null; type = type.getSuperclass()) {
            try { Field field = type.getDeclaredField(name); field.setAccessible(true); field.set(object, value); return; }
            catch (NoSuchFieldException ignored) { }
        }
        throw new NoSuchFieldException(name);
    }
    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        BuiltInRegistries.BLOCK.prepareTagReload(new TagLoader.LoadResult<>(Registries.BLOCK, Map.of(
            BlockTags.WASHED_AWAY_BY_FLUIDS, List.of(Blocks.AIR.builtInRegistryHolder(), Blocks.WATER.builtInRegistryHolder(), Blocks.SHORT_GRASS.builtInRegistryHolder()),
            BlockTags.ENABLES_BUBBLE_COLUMN_DRAG_DOWN, List.of(), BlockTags.ENABLES_BUBBLE_COLUMN_PUSH_UP, List.of(),
            BlockTags.SPELEOTHEMS, List.of(), BlockTags.FENCES, List.of(), BlockTags.WALLS, List.of(), BlockTags.SHULKER_BOXES, List.of()))).apply();
        BuiltInRegistries.FLUID.prepareTagReload(new TagLoader.LoadResult<>(Registries.FLUID, Map.of(
            FluidTags.WATER, List.of(Fluids.WATER.builtInRegistryHolder(), Fluids.FLOWING_WATER.builtInRegistryHolder()),
            FluidTags.LAVA, List.of(Fluids.LAVA.builtInRegistryHolder(), Fluids.FLOWING_LAVA.builtInRegistryHolder()),
            FluidTags.BUBBLE_COLUMN_CAN_OCCUPY, List.of(Fluids.WATER.builtInRegistryHolder())))).apply();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var level = (FakeLevel) unsafe.allocateInstance(FakeLevel.class);
        attributes = EnvironmentAttributeSystem.builder().build();
        rules = new GameRules(FeatureFlags.DEFAULT_FLAGS);
        var grass = Blocks.SHORT_GRASS.defaultBlockState();
        if (grass.hasBlockEntity() || PoiTypes.hasPoi(grass) || !grass.getFluidState().isEmpty()
                || !grass.getCollisionShape(level, POS).isEmpty() || grass.getPostProcessPos(level, POS) != null)
            throw new AssertionError("unsupported short grass side effects");
        out.println("BEGIN_RESULT");
        for (var name : List.of("down", "side")) {
            blocks.clear(); checks.clear(); counter = 2; random = RandomSource.create(42);
            set(level, "random", random);
            blocks.put(POS, Blocks.WATER.defaultBlockState());
            blocks.put(name.equals("down") ? POS.below() : POS.east(), Blocks.SHORT_GRASS.defaultBlockState());
            var bt = new LevelChunkTicks<Block>(List.of()); var ft = new LevelChunkTicks<Fluid>(List.of());
            blockAccess = new LevelTicks<>(p -> true); fluidAccess = new LevelTicks<>(p -> true);
            blockAccess.addContainer(new ChunkPos(0, 0), bt); fluidAccess.addContainer(new ChunkPos(0, 0), ft);
            updater = new CollectingNeighborUpdater(level, 100000);
            var spy = (SpyWater) unsafe.allocateInstance(SpyWater.class);
            for (Class<?> type = WaterFluid.Source.class; type != Object.class; type = type.getSuperclass()) {
                for (var member : type.getDeclaredFields()) {
                    if (!java.lang.reflect.Modifier.isStatic(member.getModifiers())) {
                        member.setAccessible(true);
                        member.set(spy, member.get(Fluids.WATER));
                    }
                }
            }
            spy.tick(level, POS, get(POS), get(POS).getFluidState());
            out.println("case " + name);
            for (var p : List.of(POS, POS.below(), POS.north(), POS.south(), POS.west(), POS.east())) {
                var state = get(p);
                out.printf("state %d,%d,%d %s %s%n", p.getX(), p.getY(), p.getZ(),
                    BuiltInRegistries.BLOCK.getKey(state.getBlock()), state.is(Blocks.WATER) ? state.getValue(LiquidBlock.LEVEL) : "-");
            }
            out.println("drops " + spy.drops);
            for (var p : checks) out.printf("light %d,%d,%d%n", p.getX(), p.getY(), p.getZ());
            for (var tick : bt.pack(100)) { var p = tick.pos(); out.printf("block %s %d,%d,%d %d%n", BuiltInRegistries.BLOCK.getKey(tick.type()), p.getX(), p.getY(), p.getZ(), tick.delay()); }
            for (var tick : ft.pack(100)) { var p = tick.pos(); out.printf("fluid %s %d,%d,%d %d%n", BuiltInRegistries.FLUID.getKey(tick.type()), p.getX(), p.getY(), p.getZ(), tick.delay()); }
            out.println("counter " + counter);
        }
        out.println("END_RESULT");
    }
}
