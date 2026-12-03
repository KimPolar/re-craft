import java.util.*;
import com.google.gson.*;
import net.minecraft.SharedConstants;
import net.minecraft.client.multiplayer.ClientLevel;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.stats.Stat;
import net.minecraft.tags.*;
import net.minecraft.util.RandomSource;
import net.minecraft.world.attribute.EnvironmentAttributeSystem;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.flag.*;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.DoubleBlockHalf;
import net.minecraft.world.level.gameevent.GameEvent;
import net.minecraft.world.level.material.*;
import net.minecraft.world.level.redstone.*;
import net.minecraft.world.phys.Vec3;

/** Java's playerWillDestroy, removeBlock and neighbor callbacks on an isolated world. */
public class SeagrassPlayerBreakOracle {
    static final BlockPos LOWER = new BlockPos(8, 10, 8);

    static class TestPlayer extends Player {
        boolean creative;
        TestPlayer() { super(null, null); }
        @Override public GameType gameMode() { return creative ? GameType.CREATIVE : GameType.SURVIVAL; }
        @Override public boolean preventsBlockDrops() { return creative; }
        @Override public ItemStack getMainHandItem() { return ItemStack.EMPTY; }
    }

    static class StatisticsPlayer extends ServerPlayer {
        JsonArray awards;
        float exhaustion;
        StatisticsPlayer() { super(null, null, null, null); }
        @Override public void awardStat(Stat<?> stat) { awards.add(stat.getName()); }
        @Override public void awardStat(Stat<?> stat, int amount) {
            if (amount != 1) throw new AssertionError("unexpected stat amount");
            awards.add(stat.getName());
        }
        @Override public void causeFoodExhaustion(float amount) { exhaustion += amount; }
    }

    static class StatisticsLevel extends ServerLevel {
        StatisticsLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
    }

    // A ClientLevel avoids evaluating loot during playerWillDestroy; the
    // installed loot tables and random streams are compared separately.
    static class World extends ClientLevel {
        Map<BlockPos, BlockState> blocks;
        RandomSource random;
        CollectingNeighborUpdater updater;
        EnvironmentAttributeSystem attributes;
        Set<String> pending;
        JsonArray fluidTicks, changes, events, automaticLoot;
        World() { super(null, null, null, null, 0, 0, null, false, 0L, 0); }
        @Override public boolean isClientSide() { return false; }
        @Override public RandomSource getRandom() { return random; }
        @Override public ResourceKey<Level> dimension() { return Level.OVERWORLD; }
        @Override public FeatureFlagSet enabledFeatures() { return FeatureFlags.DEFAULT_FLAGS; }
        @Override public EnvironmentAttributeSystem environmentAttributes() { return attributes; }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 32; }
        @Override public BlockState getBlockState(BlockPos pos) { return blocks.getOrDefault(pos, Blocks.STONE.defaultBlockState()); }
        @Override public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }
        @Override public void neighborChanged(BlockPos pos, Block block, Orientation orientation) { updater.neighborChanged(pos, block, orientation); }
        @Override public void neighborShapeChanged(Direction dir, BlockPos target, BlockPos source, BlockState state, int flags, int depth) { updater.shapeUpdate(dir, state, target, source, flags, depth); }
        @Override public boolean destroyBlock(BlockPos pos, boolean drop, Entity entity, int depth) {
            var previous = getBlockState(pos);
            if (drop) automaticLoot.add(BuiltInRegistries.BLOCK.getKey(previous.getBlock()).toString());
            return super.destroyBlock(pos, false, entity, depth);
        }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            var old = getBlockState(pos);
            if (old == state) return false;
            blocks.put(pos.immutable(), state);
            var change = new JsonArray(); change.add(pos.getX()); change.add(pos.getY()); change.add(pos.getZ());
            change.add(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()); change.add(flags); changes.add(change);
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
        @Override public void levelEvent(Entity source, int id, BlockPos pos, int data) {
            if (id != 2001) throw new AssertionError("unexpected level event " + id);
            events.add("particle:" + pos.getY() + ":" + (source == null ? "none" : "player"));
        }
        @Override public void gameEvent(Holder<GameEvent> event, Vec3 pos, GameEvent.Context context) {
            if (event != GameEvent.BLOCK_DESTROY) throw new AssertionError("unexpected game event");
            events.add("event:" + (int) Math.floor(pos.y) + ":" + (context.sourceEntity() == null ? "none" : "player"));
        }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var registries = VanillaRegistries.createReloadableLookup(VanillaRegistries.createWorldLookup());
        for (var initializer : BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(registries)) initializer.apply();
        BuiltInRegistries.BLOCK.prepareTagReload(new TagLoader.LoadResult<>(Registries.BLOCK,
            Map.of(BlockTags.CANNOT_SUPPORT_SEAGRASS, List.of(),
                BlockTags.ENABLES_BUBBLE_COLUMN_DRAG_DOWN, List.of(),
                BlockTags.ENABLES_BUBBLE_COLUMN_PUSH_UP, List.of()))).apply();
        BuiltInRegistries.FLUID.prepareTagReload(new TagLoader.LoadResult<>(Registries.FLUID,
            Map.of(FluidTags.WATER, List.of(Fluids.WATER.builtInRegistryHolder(), Fluids.FLOWING_WATER.builtInRegistryHolder()),
                FluidTags.LAVA, List.of(Fluids.LAVA.builtInRegistryHolder(), Fluids.FLOWING_LAVA.builtInRegistryHolder()),
                FluidTags.BUBBLE_COLUMN_CAN_OCCUPY, List.of(Fluids.WATER.builtInRegistryHolder())))).apply();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var player = (TestPlayer) unsafe.allocateInstance(TestPlayer.class);
        var statsPlayer = (StatisticsPlayer) unsafe.allocateInstance(StatisticsPlayer.class);
        var statsLevel = (StatisticsLevel) unsafe.allocateInstance(StatisticsLevel.class);
        world.attributes = EnvironmentAttributeSystem.builder().build();
        out.println("BEGIN_RESULT");
        for (int part = 0; part < 3; part++) for (boolean creative : new boolean[] {false, true}) {
            world.blocks = new HashMap<>(); world.random = RandomSource.create(42);
            world.updater = new CollectingNeighborUpdater(world, 100000);
            world.pending = new HashSet<>(); world.fluidTicks = new JsonArray();
            world.changes = new JsonArray(); world.events = new JsonArray(); world.automaticLoot = new JsonArray();
            player.creative = creative;
            world.blocks.put(LOWER, part == 0 ? Blocks.SEAGRASS.defaultBlockState()
                : Blocks.TALL_SEAGRASS.defaultBlockState().setValue(DoublePlantBlock.HALF, DoubleBlockHalf.LOWER));
            if (part != 0) world.blocks.put(LOWER.above(), Blocks.TALL_SEAGRASS.defaultBlockState().setValue(DoublePlantBlock.HALF, DoubleBlockHalf.UPPER));
            var target = part == 2 ? LOWER.above() : LOWER;
            var original = world.getBlockState(target);
            var returned = original.getBlock().playerWillDestroy(world, target, original, player);
            boolean removed = world.removeBlock(target, false);
            if (removed) original.getBlock().destroy(world, target, returned);
            var row = new JsonObject(); row.addProperty("part", part); row.addProperty("creative", creative);
            row.addProperty("hardness", original.getDestroySpeed(world, target)); row.addProperty("removed", removed);
            var states = new JsonArray();
            for (var pos : List.of(LOWER, LOWER.above())) states.add(BuiltInRegistries.BLOCK.getKey(world.getBlockState(pos).getBlock()).toString());
            row.add("states", states); row.add("fluidTicks", world.fluidTicks); row.add("changes", world.changes);
            row.add("events", world.events); row.add("automaticLoot", world.automaticLoot);
            if (!creative) {
                statsPlayer.awards = new JsonArray(); statsPlayer.exhaustion = 0;
                var shears = new ItemStack(Items.SHEARS);
                shears.mineBlock(world, original, target, statsPlayer);
                // AIR suppresses loot evaluation here; the callback still
                // uses the original block object for statistics and hunger.
                original.getBlock().playerDestroy(statsLevel, statsPlayer, target, Blocks.AIR.defaultBlockState(), null, shears);
                row.add("shearsAwards", statsPlayer.awards);
                row.addProperty("exhaustion", statsPlayer.exhaustion);
            }
            out.println(row);
        }
        out.println("END_RESULT");
    }
}
