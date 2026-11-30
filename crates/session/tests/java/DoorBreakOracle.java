import com.google.gson.*;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.RandomSource;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.level.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.DoubleBlockHalf;
import net.minecraft.world.level.gameevent.GameEvent;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.redstone.CollectingNeighborUpdater;
import net.minecraft.world.phys.Vec3;

/** Execute Java door callbacks and removeBlock with a controlled vertical world. */
public class DoorBreakOracle {
    static final BlockPos SUPPORT = BlockPos.ZERO;
    static final BlockPos LOWER = SUPPORT.above();
    static final BlockPos UPPER = LOWER.above();

    static class TestPlayer extends Player {
        boolean creative;
        TestPlayer() { super(null, null); }
        @Override public GameType gameMode() { return creative ? GameType.CREATIVE : GameType.SURVIVAL; }
        @Override public boolean preventsBlockDrops() { return creative; }
        @Override public boolean hasCorrectToolForDrops(BlockState state) { return true; }
    }

    static class World extends ServerLevel {
        Map<BlockPos, BlockState> blocks;
        List<String> automaticLoot;
        List<String> events;
        CollectingNeighborUpdater updater;
        RandomSource random;
        World() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public RandomSource getRandom() { return random; }
        @Override public BlockState getBlockState(BlockPos pos) {
            return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState());
        }
        @Override public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }
        @Override public void levelEvent(Entity source, int id, BlockPos pos, int data) {
            if (id != 2001) throw new AssertionError("unexpected level event " + id);
            events.add("particle:" + pos.getY() + ":" + (source == null ? "none" : "player"));
        }
        @Override public void gameEvent(Holder<GameEvent> event, Vec3 pos, GameEvent.Context context) {
            if (event != GameEvent.BLOCK_DESTROY) throw new AssertionError("unexpected game event");
            events.add("event:" + (int) Math.floor(pos.y) + ":" + (context.sourceEntity() == null ? "none" : "player"));
        }
        @Override public boolean destroyBlock(BlockPos pos, boolean drops, Entity source, int depth) {
            BlockState previous = getBlockState(pos);
            if (previous.isAir()) return false;
            levelEvent(null, 2001, pos, Block.getId(previous));
            if (drops) automaticLoot.add(previous.getValue(DoorBlock.HALF).getSerializedName());
            boolean removed = setBlock(pos, Blocks.AIR.defaultBlockState(), 3, depth);
            if (removed) gameEvent(GameEvent.BLOCK_DESTROY, pos, GameEvent.Context.of(source, previous));
            return removed;
        }
        @Override public boolean setBlock(BlockPos pos, BlockState state, int flags, int depth) {
            if (getBlockState(pos) == state) return false;
            blocks.put(pos.immutable(), state);
            if ((flags & 16) == 0 && depth > 0) {
                for (Direction offset : new Direction[]{Direction.DOWN, Direction.UP}) {
                    BlockPos neighbor = pos.relative(offset);
                    BlockState before = getBlockState(neighbor);
                    if (!(before.getBlock() instanceof DoorBlock)) continue;
                    updater.shapeUpdate(offset.getOpposite(), state, neighbor, pos, flags & -34, depth - 1);
                }
            }
            return true;
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var world = (World) unsafe.allocateInstance(World.class);
        var player = (TestPlayer) unsafe.allocateInstance(TestPlayer.class);
        var rows = new JsonArray();
        for (var block : BuiltInRegistries.BLOCK) {
            if (!(block instanceof DoorBlock)) continue;
            for (int scenario = 0; scenario < 6; scenario++) {
                world.blocks = new HashMap<>(); world.automaticLoot = new ArrayList<>();
                world.events = new ArrayList<>();
                world.updater = new CollectingNeighborUpdater(world, 1_000_000);
                world.random = RandomSource.create(0);
                world.blocks.put(SUPPORT, Blocks.STONE.defaultBlockState());
                world.blocks.put(LOWER, block.defaultBlockState().setValue(DoorBlock.HALF, DoubleBlockHalf.LOWER));
                world.blocks.put(UPPER, block.defaultBlockState().setValue(DoorBlock.HALF, DoubleBlockHalf.UPPER));
                if (scenario == 5) {
                    Block other = block == Blocks.IRON_DOOR ? Blocks.OAK_DOOR : Blocks.IRON_DOOR;
                    world.blocks.put(UPPER, other.defaultBlockState().setValue(DoorBlock.HALF, DoubleBlockHalf.UPPER));
                }
                player.creative = scenario == 2 || scenario == 3 || scenario == 5;
                BlockPos target = scenario % 2 == 0 ? LOWER : UPPER;
                boolean removed;
                String playerLoot = null;
                if (scenario == 4) {
                    removed = world.removeBlock(SUPPORT, false);
                } else {
                    BlockState original = world.getBlockState(target);
                    original.getBlock().playerWillDestroy(world, target, original, player);
                    removed = world.removeBlock(target, false);
                    if (!player.creative && removed) playerLoot = original.getValue(DoorBlock.HALF).getSerializedName();
                }
                JsonObject row = new JsonObject();
                row.addProperty("id", BuiltInRegistries.BLOCK.getKey(block).toString());
                row.addProperty("scenario", scenario); row.addProperty("removed", removed);
                row.addProperty("lower_air", world.getBlockState(LOWER).isAir());
                row.addProperty("upper_air", world.getBlockState(UPPER).isAir());
                row.add("automatic_loot", new Gson().toJsonTree(world.automaticLoot));
                row.addProperty("player_loot", playerLoot);
                row.add("events", new Gson().toJsonTree(world.events));
                rows.add(row);
            }
        }
        Files.writeString(Path.of(args[0]), new GsonBuilder().serializeNulls().create().toJson(rows));
    }
}
