import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkHolder;
import net.minecraft.server.level.ChunkMap;
import net.minecraft.server.level.ChunkResult;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.thread.BlockableEventLoop;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import sun.misc.Unsafe;

/** Observe overlapping accessible, block and entity futures in Java 26.3. */
public class AccessibleOverlapOracle {
    static Unsafe unsafe;
    static final List<String> events = new ArrayList<>();

    static class Loop extends BlockableEventLoop<Runnable> {
        Loop() { super("accessible-overlap-oracle", false); }
        @Override protected boolean shouldRun(Runnable task) { return true; }
        @Override protected Thread getRunningThread() { return null; }
        @Override public Runnable wrapRunnable(Runnable task) { return task; }
        @Override public void execute(Runnable task) { events.add("block"); }
    }
    static class Holder extends ChunkHolder {
        ChunkPos position;
        CompletableFuture<ChunkResult<ChunkAccess>> full;
        CompletableFuture<ChunkResult<ChunkAccess>> light;
        Holder() { super(null, 0, null, null, null, null); }
        @Override public ChunkPos getPos() { return position; }
        @Override public CompletableFuture<ChunkResult<ChunkAccess>> scheduleChunkGenerationTask(
                ChunkStatus status, ChunkMap map) {
            if (status == ChunkStatus.FULL) return full;
            if (status == ChunkStatus.INITIALIZE_LIGHT) return light;
            throw new AssertionError("unexpected stage " + status);
        }
    }
    static class MapView extends ChunkMap {
        Map<Long, Holder> holders;
        MapView() { super(null, null, null, null, null, null, null, null, null, null, 0, false); }
        @Override public ChunkHolder getUpdatingChunkIfPresent(long position) { return holders.get(position); }
    }
    static void set(Class<?> type, Object object, String name, Object value) throws Exception {
        var field = type.getDeclaredField(name);
        field.setAccessible(true);
        field.set(object, value);
    }
    static String state(CompletableFuture<ChunkResult<LevelChunk>> future) {
        if (!future.isDone()) return "waiting";
        if (future.isCompletedExceptionally()) return "exception";
        return future.join().isSuccess() ? "available" : "unavailable";
    }
    static class Fixture {
        MapView map;
        Holder[] holders = new Holder[25];
        LevelChunk chunk;
        ProtoChunk proto;
        Fixture() throws Exception {
            map = (MapView) unsafe.allocateInstance(MapView.class);
            map.holders = new HashMap<>();
            set(ChunkMap.class, map, "mainThreadExecutor", new Loop());
            set(ChunkMap.class, map, "level", unsafe.allocateInstance(ServerLevel.class));
            chunk = (LevelChunk) unsafe.allocateInstance(LevelChunk.class);
            proto = (ProtoChunk) unsafe.allocateInstance(ProtoChunk.class);
            for (int i = 0; i < 25; i++) {
                var holder = (Holder) unsafe.allocateInstance(Holder.class);
                holder.position = new ChunkPos(i % 5 - 2, i / 5 - 2);
                holder.full = new CompletableFuture<>();
                holder.light = new CompletableFuture<>();
                holders[i] = holder;
                map.holders.put(holder.position.pack(), holder);
            }
        }
        Holder holder(int x, int z) { return holders[(z + 2) * 5 + x + 2]; }
        void finishExcept(CompletableFuture<ChunkResult<ChunkAccess>> last) {
            for (var holder : holders) {
                if (holder.full != last) holder.full.complete(ChunkResult.of(chunk));
                if (holder.light != last) holder.light.complete(ChunkResult.of(proto));
            }
        }
    }

    static void listeners(String name) throws Exception {
        events.clear();
        var fixture = new Fixture();
        var last = fixture.holder(0, 0).full;
        if (name.equals("ready")) fixture.finishExcept(null);
        var accessible = fixture.map.prepareAccessibleChunk(fixture.holder(0, 0));
        for (var label : List.of("A", "B", "C", "D")) {
            accessible.thenAccept(result -> { if (result.isSuccess()) events.add(label); });
        }
        if (!name.equals("ready")) {
            if (name.equals("unavailable")) fixture.holder(-1, -1).light.complete(ChunkResult.error("missing"));
            if (name.equals("exception")) fixture.holder(-1, -1).light.completeExceptionally(new IllegalStateException("failed"));
            fixture.finishExcept(last);
            if (name.equals("cancel")) accessible.complete(ChunkHolder.UNLOADED_LEVEL_CHUNK);
        }
        String before = state(accessible);
        if (!name.equals("ready")) last.complete(ChunkResult.of(fixture.chunk));
        System.out.println("listeners|" + name + "|" + before + "|" + state(accessible) + "|" + String.join(",", events));
    }

    static void overlap(String order, boolean duplicate) throws Exception {
        events.clear();
        var fixture = new Fixture();
        var center = fixture.holder(0, 0);
        if (duplicate) fixture.holder(1, 1).light = center.full;
        CompletableFuture<ChunkResult<LevelChunk>> accessible = null, block = null, entity = null;
        for (char part : order.toCharArray()) {
            switch (part) {
                case 'A' -> accessible = fixture.map.prepareAccessibleChunk(center);
                case 'B' -> block = fixture.map.prepareTickingChunk(center);
                case 'E' -> entity = fixture.map.prepareEntityTickingChunk(center);
                default -> throw new AssertionError(part);
            }
        }
        accessible.thenAccept(result -> { if (result.isSuccess()) events.add("accessible"); });
        entity.thenAccept(result -> events.add("entity"));
        fixture.finishExcept(center.full);
        String before = state(accessible) + "," + state(block) + "," + state(entity);
        center.full.complete(ChunkResult.of(fixture.chunk));
        System.out.println("overlap|" + order + "|" + duplicate + "|" + before + "|"
            + state(accessible) + "," + state(block) + "," + state(entity) + "|" + String.join(",", events));
    }

    static void adjacent(boolean reverse) throws Exception {
        events.clear();
        var fixture = new Fixture();
        var first = fixture.holder(0, 0);
        var second = fixture.holder(1, 0);
        CompletableFuture<ChunkResult<LevelChunk>> a, b;
        if (reverse) {
            b = fixture.map.prepareAccessibleChunk(second);
            a = fixture.map.prepareAccessibleChunk(first);
        } else {
            a = fixture.map.prepareAccessibleChunk(first);
            b = fixture.map.prepareAccessibleChunk(second);
        }
        a.thenAccept(result -> { if (result.isSuccess()) events.add("A"); });
        b.thenAccept(result -> { if (result.isSuccess()) events.add("B"); });
        var last = fixture.holder(1, 1).light;
        fixture.finishExcept(last);
        String before = state(a) + "," + state(b);
        last.complete(ChunkResult.of(fixture.proto));
        System.out.println("adjacent|" + reverse + "|" + before + "|" + state(a) + "," + state(b) + "|" + String.join(",", events));
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        var field = Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        unsafe = (Unsafe) field.get(null);
        System.out.println("BEGIN_RESULT");
        for (var name : List.of("success", "ready", "unavailable", "exception", "cancel")) listeners(name);
        for (var order : List.of("ABE", "AEB", "BAE", "BEA", "EAB", "EBA")) {
            overlap(order, false);
            overlap(order, true);
        }
        adjacent(false);
        adjacent(true);
        System.out.println("END_RESULT");
    }
}
