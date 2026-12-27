import it.unimi.dsi.fastutil.longs.Long2ObjectLinkedOpenHashMap;
import java.lang.reflect.Field;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkHolder;
import net.minecraft.server.level.ChunkMap;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.world.entity.EntityDimensions;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;
import sun.misc.Unsafe;

/** Call 26.3's real visible map, hasChunk and inflated entity check. */
public final class VisibleHoldersOracle {
    static Unsafe unsafe;

    static class View extends ChunkMap {
        View() { super(null, null, null, null, null, null, null, null, null, null, 0, false); }
        boolean promote() { return promoteChunkMap(); }
    }

    static class Player extends ServerPlayer {
        ServerLevel world;
        Player() { super(null, null, null, null); }
        @Override public ServerLevel level() { return world; }
    }

    static void field(Object target, Class<?> owner, String name, Object value) throws Exception {
        unsafe.putObject(target, unsafe.objectFieldOffset(owner.getDeclaredField(name)), value);
    }

    static void modified(View map) throws Exception {
        unsafe.putBoolean(map, unsafe.objectFieldOffset(ChunkMap.class.getDeclaredField("modified")), true);
    }

    static ChunkHolder holder(int x, int z, int level) {
        return new ChunkHolder(new ChunkPos(x, z), level, LevelHeightAccessor.create(0, 256), null,
            (position, old, next, set) -> set.accept(next), null);
    }

    static void emit(String name, ServerChunkCache cache, boolean promoted) {
        System.out.println("V " + name + " " + (cache.hasChunk(0, 0) ? 1 : 0) + " "
            + (cache.hasChunk(1, 0) ? 1 : 0) + " " + (promoted ? 1 : 0));
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        Field instance = Unsafe.class.getDeclaredField("theUnsafe");
        instance.setAccessible(true);
        unsafe = (Unsafe) instance.get(null);
        var map = (View) unsafe.allocateInstance(View.class);
        var updating = new Long2ObjectLinkedOpenHashMap<ChunkHolder>();
        field(map, ChunkMap.class, "updatingChunkMap", updating);
        field(map, ChunkMap.class, "visibleChunkMap", new Long2ObjectLinkedOpenHashMap<ChunkHolder>());
        var cache = (ServerChunkCache) unsafe.allocateInstance(ServerChunkCache.class);
        field(cache, ServerChunkCache.class, "chunkMap", map);
        long center = new ChunkPos(0, 0).pack();
        long east = new ChunkPos(1, 0).pack();

        emit("initial", cache, map.promote());
        var first = holder(0, 0, 33);
        updating.put(center, first); modified(map);
        emit("insert-before", cache, false);
        emit("insert-after", cache, map.promote());
        first.setTicketLevel(34);
        emit("demote", cache, map.promote());
        first.setTicketLevel(32);
        emit("repromote", cache, map.promote());
        var neighbor = holder(1, 0, 32);
        updating.put(east, neighbor); modified(map);
        emit("neighbor-before", cache, false);
        emit("neighbor-after", cache, map.promote());
        first.setTicketLevel(100);
        updating.remove(center); modified(map);
        var replacement = holder(0, 0, 33);
        updating.put(center, replacement); modified(map);
        emit("replace-before", cache, false);
        emit("replace-after", cache, map.promote());
        replacement.setTicketLevel(34);
        emit("replacement-demote", cache, map.promote());

        updating.clear();
        for (int x = -2; x <= 2; x++) for (int z = -2; z <= 2; z++) {
            if ((x == -1 && z == 0) || (x == 1 && z == 1)) continue;
            int level = ((x + z) & 3) == 0 ? 34 : 33;
            var h = holder(x, z, level);
            updating.put(new ChunkPos(x, z).pack(), h);
        }
        modified(map);
        if (!map.promote()) throw new AssertionError("visible map was not promoted");
        var level = (ServerLevel) unsafe.allocateInstance(ServerLevel.class);
        field(level, ServerLevel.class, "chunkSource", cache);
        var player = (Player) unsafe.allocateInstance(Player.class);
        player.world = level;
        var dimensions = EntityDimensions.scalable(0.6f, 1.8f);
        double[] boundaries = {-32.0, -16.0, 0.0, 16.0, 32.0};
        double[] offsets = {-1.300000011920929, -1.3, -0.7, 0.0, 0.7, 1.3, 1.300000011920929};
        for (double bx : boundaries) for (double ox : offsets)
            for (double bz : boundaries) for (double oz : offsets) {
                double x = bx + ox;
                double z = bz + oz;
                player.setBoundingBox(dimensions.makeBoundingBox(x, 64.0, z));
                output.println("C " + Long.toUnsignedString(Double.doubleToRawLongBits(x), 16)
                    + " " + Long.toUnsignedString(Double.doubleToRawLongBits(z), 16)
                    + " " + (player.touchingUnloadedChunk() ? 1 : 0));
                for (float scale : new float[] {0.0625f, 0.25f, 1.0f, 4.0f, 16.0f}) {
                    player.setBoundingBox(dimensions.scale(scale).makeBoundingBox(x, 64.0, z));
                    output.println("S " + Long.toUnsignedString(Double.doubleToRawLongBits(x), 16)
                        + " " + Long.toUnsignedString(Double.doubleToRawLongBits(z), 16)
                        + " " + scale + " " + (player.touchingUnloadedChunk() ? 1 : 0));
                }
            }
    }
}
