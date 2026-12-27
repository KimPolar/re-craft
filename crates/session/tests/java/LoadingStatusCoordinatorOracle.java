import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executor;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkHolder;
import net.minecraft.server.level.ChunkMap;
import net.minecraft.server.level.ChunkResult;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.entity.ChunkStatusUpdateListener;
import sun.misc.Unsafe;

/** Compares status delivery from real 26.3 holders and their futures. */
public final class LoadingStatusCoordinatorOracle {
    static class Holder extends ChunkHolder {
        Holder() {
            super(new ChunkPos(0, 0), 34, LevelHeightAccessor.create(0, 256),
                null, (pos, old, next, set) -> set.accept(next), null);
        }
        void update(MapView map, Executor executor) { updateFutures(map, executor); }
    }
    static class MapView extends ChunkMap {
        CompletableFuture<ChunkResult<LevelChunk>> full, block, entity;
        MapView() { super(null, null, null, null, null, null, null, null, null, null, 0, false); }
        @Override public CompletableFuture<ChunkResult<LevelChunk>> prepareAccessibleChunk(ChunkHolder holder) {
            return full = new CompletableFuture<>();
        }
        @Override public CompletableFuture<ChunkResult<LevelChunk>> prepareTickingChunk(ChunkHolder holder) {
            return block = new CompletableFuture<>();
        }
        @Override public CompletableFuture<ChunkResult<LevelChunk>> prepareEntityTickingChunk(ChunkHolder holder) {
            return entity = new CompletableFuture<>();
        }
    }
    static class Queue implements Executor {
        final ArrayDeque<Runnable> tasks = new ArrayDeque<>();
        final List<String> statuses = new ArrayList<>();
        @Override public void execute(Runnable task) { tasks.add(task); }
        void drain() { while (!tasks.isEmpty()) tasks.remove().run(); }
    }
    static class Fixture {
        Holder holder = new Holder();
        final MapView map;
        final Queue queue = new Queue();
        final LevelChunk chunk;
        Fixture(Unsafe unsafe) throws Exception {
            map = (MapView) unsafe.allocateInstance(MapView.class);
            chunk = (LevelChunk) unsafe.allocateInstance(LevelChunk.class);
            var listener = ChunkMap.class.getDeclaredField("chunkStatusListener");
            listener.setAccessible(true);
            listener.set(map, (ChunkStatusUpdateListener) (pos, status) ->
                queue.statuses.add(status.toString()));
            holder.update(map, queue);
        }
        void level(int level) { holder.setTicketLevel(level); holder.update(map, queue); }
        void replaceHolder() { holder = new Holder(); holder.update(map, queue); }
        String result(String name) { return name + "|" + String.join(",", queue.statuses); }
    }
    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        var field = Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (Unsafe) field.get(null);

        var lifecycle = new Fixture(unsafe);
        lifecycle.level(31);
        lifecycle.map.entity.complete(ChunkResult.of(lifecycle.chunk));
        lifecycle.queue.drain();
        lifecycle.level(32);
        lifecycle.level(33);
        lifecycle.level(34);

        var retired = new Fixture(unsafe);
        retired.level(33);
        retired.map.full.complete(ChunkResult.of(retired.chunk));
        retired.level(34);
        retired.replaceHolder();
        retired.queue.drain();

        System.out.println("BEGIN_RESULT");
        System.out.println(lifecycle.result("lifecycle"));
        System.out.println(retired.result("retired"));
        System.out.println("END_RESULT");
    }
}
