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

/** Real 26.3 holder transitions with independently completed futures. */
public final class TickingStatusBridgeOracle {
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
        final Holder holder = new Holder();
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
        void block() { map.block.complete(ChunkResult.of(chunk)); }
        void entity() { map.entity.complete(ChunkResult.of(chunk)); }
        void finish(String name) {
            queue.drain();
            System.out.println("S " + name + " " + (queue.statuses.isEmpty()
                ? "-" : String.join(",", queue.statuses)));
        }
    }
    static void dependentOrder(boolean allOf, boolean cancelMiddle, boolean mixed) {
        var queue = new Queue();
        var dependency = new CompletableFuture<Void>();
        CompletableFuture<Void> source = allOf
            ? CompletableFuture.allOf(dependency).thenApply(value -> null)
            : dependency;
        var confirmations = new ArrayList<CompletableFuture<Void>>();
        for (String label : List.of("A", "B", "C")) {
            var confirmation = new CompletableFuture<Void>();
            confirmation.thenRunAsync(() -> queue.statuses.add(label), queue);
            confirmations.add(confirmation);
            source.thenAccept(value -> confirmation.complete(null));
            if (mixed && label.equals("A")) {
                source.thenAccept(value -> queue.execute(() -> queue.statuses.add("P")));
            }
        }
        if (cancelMiddle) confirmations.get(1).cancel(false);
        dependency.complete(null);
        queue.drain();
        System.out.println("M " + (allOf ? "allof" : "direct")
            + (cancelMiddle ? "_cancel" : "") + (mixed ? "_mixed" : "")
            + " " + String.join(",", queue.statuses));
    }
    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        var field = Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (Unsafe) field.get(null);
        Fixture f;
        f = new Fixture(unsafe); f.level(32); f.block(); f.finish("block");
        f = new Fixture(unsafe); f.level(31); f.entity(); f.finish("entity");
        f = new Fixture(unsafe); f.level(32); f.level(33); f.block(); f.finish("block_cancel");
        f = new Fixture(unsafe); f.level(32); f.block(); f.level(33); f.finish("block_late");
        f = new Fixture(unsafe); f.level(31); f.level(32); f.entity(); f.finish("entity_cancel");
        f = new Fixture(unsafe); f.level(31); f.entity(); f.level(32); f.finish("entity_late");
        f = new Fixture(unsafe); f.level(32); f.block(); f.level(31); f.entity(); f.finish("block_entity");
        f = new Fixture(unsafe); f.level(31); f.map.entity.completeExceptionally(new IllegalStateException()); f.finish("entity_failed");
        f = new Fixture(unsafe); f.level(32); f.map.block.completeExceptionally(new IllegalStateException()); f.finish("block_failed");
        dependentOrder(false, false, false);
        dependentOrder(false, true, false);
        dependentOrder(true, false, false);
        dependentOrder(true, false, true);
    }
}
