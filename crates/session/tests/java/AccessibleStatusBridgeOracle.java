import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executor;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkHolder;
import net.minecraft.server.level.ChunkMap;
import net.minecraft.server.level.ChunkResult;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.entity.ChunkStatusUpdateListener;
import sun.misc.Unsafe;

/** Real holder updateFutures with ChunkMap's real accessible future. */
public class AccessibleStatusBridgeOracle {
    static Unsafe unsafe;
    static class Queue implements Executor {
        List<String> events = new ArrayList<>();
        ArrayDeque<Runnable> tasks = new ArrayDeque<>();
        @Override public void execute(Runnable task) { events.add("queued"); tasks.add(task); }
        void drain() {
            while (!tasks.isEmpty()) {
                events.add("run");
                tasks.remove().run();
            }
        }
    }
    static class Holder extends ChunkHolder {
        CompletableFuture<ChunkResult<ChunkAccess>> full = new CompletableFuture<>();
        CompletableFuture<ChunkResult<ChunkAccess>> light = new CompletableFuture<>();
        Holder(ChunkPos pos) {
            super(pos, 34, LevelHeightAccessor.create(0, 256), null,
                (chunk, old, next, set) -> set.accept(next), null);
        }
        @Override public CompletableFuture<ChunkResult<ChunkAccess>> scheduleChunkGenerationTask(
                ChunkStatus status, ChunkMap map) {
            if (status == ChunkStatus.FULL) return full;
            if (status == ChunkStatus.INITIALIZE_LIGHT) return light;
            throw new AssertionError("unexpected stage " + status);
        }
        void update(MapView map, Executor executor) { updateFutures(map, executor); }
    }
    static class MapView extends ChunkMap {
        Map<Long, Holder> holders;
        MapView() { super(null, null, null, null, null, null, null, null, null, null, 0, false); }
        @Override public ChunkHolder getUpdatingChunkIfPresent(long pos) { return holders.get(pos); }
    }
    static class Fixture {
        MapView map;
        Holder[] holders = new Holder[9];
        Holder center;
        Queue queue = new Queue();
        LevelChunk full;
        ProtoChunk proto;
        Fixture() throws Exception {
            map = (MapView) unsafe.allocateInstance(MapView.class);
            map.holders = new HashMap<>();
            var field = ChunkMap.class.getDeclaredField("chunkStatusListener");
            field.setAccessible(true);
            field.set(map, (ChunkStatusUpdateListener) (pos, status) -> queue.events.add("status:" + status));
            full = (LevelChunk) unsafe.allocateInstance(LevelChunk.class);
            proto = (ProtoChunk) unsafe.allocateInstance(ProtoChunk.class);
            for (int i = 0; i < 9; i++) {
                holders[i] = new Holder(new ChunkPos(i % 3 - 1, i / 3 - 1));
                map.holders.put(holders[i].getPos().pack(), holders[i]);
            }
            center = holders[4];
            center.update(map, queue);
        }
        void level(int level) { center.setTicketLevel(level); center.update(map, queue); }
        void finishNeighbors() {
            for (int i = 0; i < 9; i++) if (i != 4) holders[i].light.complete(ChunkResult.of(proto));
        }
        void finishCenter() {
            queue.events.add("complete");
            center.full.complete(ChunkResult.of(full));
        }
        void finish(String label) {
            queue.drain();
            System.out.println("B " + label + " " + String.join(",", queue.events));
        }
    }
    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        var field = Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        unsafe = (Unsafe) field.get(null);

        var late = new Fixture();
        late.level(33);
        late.finishNeighbors();
        late.finishCenter();
        late.level(34);
        late.finish("late");

        var cancelled = new Fixture();
        cancelled.level(33);
        cancelled.level(34);
        cancelled.finishNeighbors();
        cancelled.finishCenter();
        cancelled.finish("cancelled");

        var current = new Fixture();
        current.level(33);
        current.finishNeighbors();
        current.finishCenter();
        current.queue.drain();
        current.level(34);
        current.finish("current");

        var ready = new Fixture();
        ready.finishNeighbors();
        ready.finishCenter();
        ready.level(33);
        ready.level(34);
        ready.finish("ready");

        var failed = new Fixture();
        failed.level(33);
        failed.holders[0].light.complete(ChunkResult.error("missing"));
        failed.finishNeighbors();
        failed.finishCenter();
        failed.level(34);
        failed.finish("failed");

        var reentry = new Fixture();
        reentry.level(33);
        reentry.level(34);
        reentry.finishNeighbors();
        reentry.finishCenter();
        reentry.level(33);
        reentry.finish("reentry");
    }
}
