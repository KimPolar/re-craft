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

/** Observes real holder status notifications and the main-executor queue. */
public final class ChunkVisibilityOracle {
    static class Holder extends ChunkHolder {
        Holder() {
            super(new ChunkPos(0, 0), 34, LevelHeightAccessor.create(0, 256),
                null, (pos, old, next, set) -> set.accept(next), null);
        }
        void update(MapView map, Executor executor) { updateFutures(map, executor); }
    }

    static class MapView extends ChunkMap {
        List<CompletableFuture<ChunkResult<LevelChunk>>> accessible;
        List<CompletableFuture<ChunkResult<LevelChunk>>> block;
        List<CompletableFuture<ChunkResult<LevelChunk>>> entity;
        List<String> prepareEvents;
        LevelChunk chunk;
        boolean alreadyReady;
        MapView() { super(null, null, null, null, null, null, null, null, null, null, 0, false); }
        CompletableFuture<ChunkResult<LevelChunk>> make(List<CompletableFuture<ChunkResult<LevelChunk>>> list, String status) {
            if (prepareEvents != null) prepareEvents.add("prepare:" + status);
            var future = new CompletableFuture<ChunkResult<LevelChunk>>();
            list.add(future);
            if (alreadyReady) future.complete(ChunkResult.of(chunk));
            return future;
        }
        @Override public CompletableFuture<ChunkResult<LevelChunk>> prepareAccessibleChunk(ChunkHolder holder) {
            return make(accessible, "FULL");
        }
        @Override public CompletableFuture<ChunkResult<LevelChunk>> prepareTickingChunk(ChunkHolder holder) {
            return make(block, "BLOCK_TICKING");
        }
        @Override public CompletableFuture<ChunkResult<LevelChunk>> prepareEntityTickingChunk(ChunkHolder holder) {
            return make(entity, "ENTITY_TICKING");
        }
    }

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

    static class Fixture {
        Holder holder;
        MapView map;
        Queue queue;
        Fixture(Unsafe unsafe, boolean ready) throws Exception {
            queue = new Queue();
            map = (MapView) unsafe.allocateInstance(MapView.class);
            map.accessible = new ArrayList<>();
            map.block = new ArrayList<>();
            map.entity = new ArrayList<>();
            map.chunk = (LevelChunk) unsafe.allocateInstance(LevelChunk.class);
            map.alreadyReady = ready;
            var listener = ChunkMap.class.getDeclaredField("chunkStatusListener");
            listener.setAccessible(true);
            listener.set(map, (ChunkStatusUpdateListener) (pos, status) -> queue.events.add("status:" + status));
            holder = new Holder();
            holder.update(map, queue);
        }
        void level(int level) { holder.setTicketLevel(level); holder.update(map, queue); }
        void success(List<CompletableFuture<ChunkResult<LevelChunk>>> list, int index) {
            queue.events.add("complete");
            list.get(index).complete(ChunkResult.of(map.chunk));
        }
        void trackConfirmation(String name) throws Exception {
            var field = ChunkHolder.class.getDeclaredField("pendingFullStateConfirmation");
            field.setAccessible(true);
            var pending = (CompletableFuture<?>) field.get(holder);
            pending.whenComplete((value, error) -> {
                if (pending.isCancelled()) queue.events.add("cancel:" + name);
            });
        }
        void finish(String name) {
            queue.drain();
            System.out.println("S " + name + " " + String.join(",", queue.events));
        }
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        var field = Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (Unsafe) field.get(null);

        var full = new Fixture(unsafe, false);
        full.level(33);
        full.success(full.map.accessible, 0);
        full.finish("full");

        var pending = new Fixture(unsafe, false);
        pending.level(31);
        pending.success(pending.map.accessible, 0);
        pending.success(pending.map.block, 0);
        pending.success(pending.map.entity, 0);
        pending.finish("pending");

        var ready = new Fixture(unsafe, true);
        ready.level(31);
        ready.finish("ready");

        var late = new Fixture(unsafe, false);
        late.level(31);
        late.success(late.map.entity, 0);
        late.level(34);
        late.finish("late");

        var cancelled = new Fixture(unsafe, false);
        cancelled.level(31);
        cancelled.level(32);
        cancelled.success(cancelled.map.entity, 0);
        cancelled.finish("cancelled");

        var unavailable = new Fixture(unsafe, false);
        unavailable.level(31);
        unavailable.map.entity.get(0).complete(ChunkResult.error("unavailable"));
        unavailable.finish("unavailable");

        var exceptional = new Fixture(unsafe, false);
        exceptional.level(31);
        exceptional.map.entity.get(0).completeExceptionally(new IllegalStateException("failed"));
        exceptional.finish("exceptional");

        var precompleted = new Fixture(unsafe, false);
        precompleted.level(33);
        precompleted.success(precompleted.map.accessible, 0);
        precompleted.level(31);
        precompleted.success(precompleted.map.entity, 0);
        precompleted.finish("precompleted");

        var reentry = new Fixture(unsafe, false);
        reentry.level(31);
        reentry.level(34);
        reentry.level(32);
        reentry.success(reentry.map.entity, 0);
        reentry.success(reentry.map.block, 1);
        reentry.finish("reentry");

        var retry = new Fixture(unsafe, false);
        retry.level(31);
        retry.map.entity.get(0).complete(ChunkResult.error("unavailable"));
        retry.level(32);
        retry.level(31);
        retry.success(retry.map.entity, 1);
        retry.finish("retry");

        var promotionOrder = new Fixture(unsafe, false);
        promotionOrder.map.prepareEvents = promotionOrder.queue.events;
        promotionOrder.level(33);
        promotionOrder.trackConfirmation("FULL");
        promotionOrder.level(32);
        promotionOrder.trackConfirmation("BLOCK_TICKING");
        promotionOrder.level(31);
        promotionOrder.finish("cancel-order");

        var demotionOrder = new Fixture(unsafe, false);
        demotionOrder.level(31);
        demotionOrder.map.accessible.get(0).thenAccept(value -> demotionOrder.queue.events.add("source:FULL"));
        demotionOrder.map.block.get(0).thenAccept(value -> demotionOrder.queue.events.add("source:BLOCK_TICKING"));
        demotionOrder.map.entity.get(0).thenAccept(value -> demotionOrder.queue.events.add("source:ENTITY_TICKING"));
        demotionOrder.trackConfirmation("ENTITY_TICKING");
        demotionOrder.level(34);
        demotionOrder.finish("demote-order");
    }
}
