import java.util.List;
import java.util.concurrent.Executor;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkHolder;
import net.minecraft.server.level.DistanceManager;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.NaturalSpawner;
import net.minecraft.world.level.TicketStorage;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LevelChunk;

/** Calls the real per-chunk spawning pass with an empty category list. */
public class InhabitedTimeOracle {
    static sun.misc.Unsafe unsafe;

    static void set(Class<?> owner, Object target, String name, Object value) throws Exception {
        var field = owner.getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
    }

    static class World extends ServerLevel {
        int thunderCalls;
        World() { super(null, null, null, null, null, null, false, 0, List.of(), false); }
        @Override public void tickThunder(LevelChunk chunk) { thunderCalls++; }
    }

    static class Distance extends DistanceManager {
        boolean ticking;
        Distance() { super((TicketStorage) null, (Executor) null, (Executor) null); }
        @Override protected boolean isChunkToRemove(long pos) { return false; }
        @Override protected ChunkHolder getChunk(long pos) { return null; }
        @Override protected ChunkHolder updateChunkScheduling(long pos, int level, ChunkHolder holder, int oldLevel) { return null; }
        @Override public boolean inEntityTickingRange(long pos) { return ticking; }
    }

    static class Cache extends ServerChunkCache {
        Cache() { super(null, null, null, null, null, null, 0, 0, false, null); }
    }

    static class Chunk extends LevelChunk {
        Chunk() { super((Level) null, new ChunkPos(0, 0)); }
        @Override public ChunkPos getPos() { return new ChunkPos(0, 0); }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        unsafe = (sun.misc.Unsafe) field.get(null);
        var method = ServerChunkCache.class.getDeclaredMethod(
            "tickSpawningChunk", LevelChunk.class, List.class, NaturalSpawner.SpawnState.class);
        method.setAccessible(true);
        for (long initial : new long[]{0, 17, -1, Long.MAX_VALUE, Long.MIN_VALUE})
            for (int ticks : new int[]{0, 1, 2, 5})
                for (boolean ticking : new boolean[]{false, true})
                    for (boolean dirty : new boolean[]{false, true}) {
                        var world = (World) unsafe.allocateInstance(World.class);
                        var distance = (Distance) unsafe.allocateInstance(Distance.class);
                        var cache = (Cache) unsafe.allocateInstance(Cache.class);
                        var chunk = (Chunk) unsafe.allocateInstance(Chunk.class);
                        distance.ticking = ticking;
                        set(ServerChunkCache.class, cache, "level", world);
                        set(ServerChunkCache.class, cache, "distanceManager", distance);
                        chunk.setInhabitedTime(initial);
                        set(ChunkAccess.class, chunk, "unsaved", dirty);
                        for (int tick = 0; tick < ticks; tick++)
                            method.invoke(cache, chunk, List.of(), null);
                        var beforeSave = chunk.isUnsaved();
                        var saved = chunk.tryMarkSaved();
                        System.out.printf("S %d %d %b %b %d %b %b %d%n", initial, ticks,
                            ticking, dirty, chunk.getInhabitedTime(), beforeSave, saved, world.thunderCalls);
                    }
    }
}
