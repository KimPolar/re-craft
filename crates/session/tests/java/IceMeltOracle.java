import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.tags.FluidTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.attribute.EnvironmentAttributeMap;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.attribute.EnvironmentAttributes;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.flag.FeatureFlagSet;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.FrostedIceBlock;
import net.minecraft.world.level.block.LiquidBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.gameevent.GameEvent;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.Fluids;
import net.minecraft.world.level.redstone.CollectingNeighborUpdater;
import net.minecraft.world.level.redstone.Orientation;
import net.minecraft.world.phys.Vec3;

/** Exercise the real IceBlock random tick, neighbor updater and game event. */
public class IceMeltOracle {
    static final BlockPos CENTER = new BlockPos(16_000_008, 2, -15_999_992);
    static final Direction[] DIRECTIONS = {
        Direction.DOWN, Direction.UP, Direction.NORTH, Direction.SOUTH, Direction.WEST, Direction.EAST
    };

    static class World extends ServerLevel {
        Map<BlockPos, BlockState> blocks;
        List<String> calls;
        RandomSource random;
        CollectingNeighborUpdater updater;
        EnvironmentAttributeSystem attributes;
        int brightness;
        int writes;
        int events;

        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public RandomSource getRandom() { return random; }
        @Override public int getBrightness(LightLayer layer, BlockPos pos) { return brightness; }
        @Override public FeatureFlagSet enabledFeatures() { return FeatureFlags.DEFAULT_FLAGS; }
        @Override public EnvironmentAttributeSystem environmentAttributes() { return attributes; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, (pos.getY() == 0 ? Blocks.STONE : Blocks.AIR).defaultBlockState());
        }
        @Override public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }
        @Override public void neighborChanged(BlockPos pos, Block block, Orientation orientation) {
            updater.neighborChanged(pos, block, orientation);
        }
        @Override public void neighborShapeChanged(Direction dir, BlockPos target, BlockPos source,
                BlockState state, int flags, int depth) {
            updater.shapeUpdate(dir, state, target, source, flags, depth);
        }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            var old = getBlockState(pos);
            if (old == state) return false;
            blocks.put(pos.immutable(), state);
            writes++;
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
        private String coordinates(BlockPos pos, int delay) {
            return (pos.getX() - CENTER.getX()) + "," + (pos.getY() - CENTER.getY()) + ","
                + (pos.getZ() - CENTER.getZ()) + ":" + delay + ":";
        }
        @Override public void scheduleTick(BlockPos pos, Fluid fluid, int delay) {
            calls.add(coordinates(pos, delay) + (fluid == Fluids.WATER ? "water" : "flowing_water"));
        }
        @Override public void scheduleTick(BlockPos pos, Block block, int delay) {
            calls.add(coordinates(pos, delay) + BuiltInRegistries.BLOCK.getKey(block).getPath());
        }
        @Override public void gameEvent(Holder<GameEvent> event, Vec3 pos, GameEvent.Context context) {
            if (event != GameEvent.BLOCK_DESTROY || !pos.equals(Vec3.atCenterOf(CENTER))
                    || context.sourceEntity() != null || !context.affectedState().is(Blocks.ICE))
                throw new AssertionError("unexpected ice game event");
            events++;
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", java.util.Collection.class);
        bind.setAccessible(true);
        bind.invoke(Fluids.WATER.builtInRegistryHolder(), List.of(FluidTags.WATER, FluidTags.BUBBLE_COLUMN_CAN_OCCUPY));
        bind.invoke(Fluids.FLOWING_WATER.builtInRegistryHolder(), List.of(FluidTags.WATER));
        bind.invoke(Blocks.MAGMA_BLOCK.builtInRegistryHolder(), List.of(BlockTags.ENABLES_BUBBLE_COLUMN_DRAG_DOWN));
        bind.invoke(Blocks.SOUL_SAND.builtInRegistryHolder(), List.of(BlockTags.ENABLES_BUBBLE_COLUMN_PUSH_UP));
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var world = (World) ((sun.misc.Unsafe) field.get(null)).allocateInstance(World.class);
        var kinds = new Block[] {Blocks.AIR, Blocks.STONE, Blocks.ICE, Blocks.FROSTED_ICE,
            Blocks.WATER, Blocks.WATER, Blocks.SAND, Blocks.RED_SAND, Blocks.GRAVEL,
            Blocks.MAGMA_BLOCK, Blocks.SOUL_SAND};
        System.out.println("BEGIN_RESULT");
        for (int light : new int[] {0, 10, 11, 15}) {
            world.brightness = light;
            for (boolean evaporates : new boolean[] {false, true}) {
                world.attributes = EnvironmentAttributeSystem.builder().addConstantLayer(
                    EnvironmentAttributeMap.builder().set(EnvironmentAttributes.WATER_EVAPORATES, evaporates).build()).build();
                for (int kind = 0; kind < kinds.length; kind++) {
                    for (int mask : new int[] {1, 2, 4, 8, 16, 32, 63}) {
                        for (long seed : new long[] {0, 42}) {
                            world.blocks = new HashMap<>();
                            world.calls = new ArrayList<>();
                            world.writes = 0;
                            world.events = 0;
                            world.random = RandomSource.create(seed);
                            world.updater = new CollectingNeighborUpdater(world, 10_000);
                            var ice = Blocks.ICE.defaultBlockState();
                            world.blocks.put(CENTER, ice);
                            for (int i = 0; i < DIRECTIONS.length; i++) {
                                var state = ((mask & (1 << i)) != 0 ? kinds[kind] : Blocks.STONE).defaultBlockState();
                                if (kind == 3 && (mask & (1 << i)) != 0)
                                    state = state.setValue(FrostedIceBlock.AGE, 1);
                                if (kind == 5 && (mask & (1 << i)) != 0)
                                    state = state.setValue(LiquidBlock.LEVEL, 1);
                                world.blocks.put(CENTER.relative(DIRECTIONS[i]), state);
                            }
                            ice.randomTick(world, CENTER, world.random);
                            var result = BuiltInRegistries.BLOCK.getKey(world.getBlockState(CENTER).getBlock()).getPath();
                            var calls = world.calls.isEmpty() ? "-" : String.join(";", world.calls);
                            System.out.printf("M %d %b %d %d %d %s %d %d %d %s%n", light, evaporates,
                                kind, mask, seed, result, world.writes, world.events, world.random.nextInt(), calls);
                        }
                    }
                }
            }
        }
        System.out.println("END_RESULT");
    }
}
