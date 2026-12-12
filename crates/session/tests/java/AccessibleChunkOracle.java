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
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import sun.misc.Unsafe;

/** Observe ChunkMap.prepareAccessibleChunk and its real 26.3 dependencies. */
public class AccessibleChunkOracle {
    static Unsafe unsafe;
    static final List<String> requests = new ArrayList<>();

    static class Holder extends ChunkHolder {
        ChunkPos position;
        CompletableFuture<ChunkResult<ChunkAccess>> future;
        Holder() { super(null, 0, null, null, null, null); }
        @Override public ChunkPos getPos() { return position; }
        @Override public CompletableFuture<ChunkResult<ChunkAccess>> scheduleChunkGenerationTask(
                ChunkStatus status, ChunkMap map) {
            requests.add(position.x() + "," + position.z() + ":" + status.getName());
            return future;
        }
    }

    static class MapView extends ChunkMap {
        Map<Long, Holder> holders;
        MapView() { super(null, null, null, null, null, null, null, null, null, null, 0, false); }
        @Override public ChunkHolder getUpdatingChunkIfPresent(long pos) { return holders.get(pos); }
    }

    static class Fixture {
        MapView map;
        Holder[] holders = new Holder[9];
        LevelChunk level;
        ProtoChunk proto;
        Fixture(int missing) throws Exception {
            map = (MapView) unsafe.allocateInstance(MapView.class);
            map.holders = new HashMap<>();
            level = (LevelChunk) unsafe.allocateInstance(LevelChunk.class);
            proto = (ProtoChunk) unsafe.allocateInstance(ProtoChunk.class);
            for (int i = 0; i < 9; i++) {
                var holder = (Holder) unsafe.allocateInstance(Holder.class);
                holder.position = new ChunkPos(i % 3 - 1, i / 3 - 1);
                holder.future = new CompletableFuture<>();
                holders[i] = holder;
                if (i != missing) map.holders.put(holder.position.pack(), holder);
            }
        }
        void complete(int index, String result) {
            var future = holders[index].future;
            switch (result) {
                case "exception" -> future.completeExceptionally(new IllegalStateException("failed"));
                case "unavailable" -> future.complete(ChunkResult.error("unavailable"));
                case "proto" -> future.complete(ChunkResult.of(proto));
                default -> future.complete(ChunkResult.of(level));
            }
        }
    }

    static String state(CompletableFuture<ChunkResult<LevelChunk>> future) {
        if (!future.isDone()) return "waiting";
        if (future.isCompletedExceptionally()) return "exception";
        return future.join().isSuccess() ? "available" : "unavailable";
    }

    static void run(String name, int missing) throws Exception {
        requests.clear();
        var fixture = new Fixture(missing);
        if (name.equals("shared")) fixture.holders[7].future = fixture.holders[1].future;
        if (name.equals("ready")) for (int i = 0; i < 9; i++) fixture.complete(i, "level");
        var future = fixture.map.prepareAccessibleChunk(fixture.holders[4]);
        var initial = state(future);
        if (missing < 0 && !name.equals("ready")) {
            for (int i = 0; i < 8; i++) {
                String result = i == 2 && name.equals("unavailable") ? "unavailable"
                    : i == 2 && name.equals("exception") ? "exception"
                    : i == 4 && name.equals("bad-center") ? "proto"
                    : i == 2 && name.equals("neighbor-proto") ? "proto" : "level";
                fixture.complete(i, result);
            }
        }
        if (name.equals("cancel")) future.complete(ChunkHolder.UNLOADED_LEVEL_CHUNK);
        var beforeLast = state(future);
        if (missing < 0 && !name.equals("ready")) fixture.complete(8, "level");
        System.out.println("A " + name + "|" + String.join(";", requests)
            + "|" + initial + "|" + beforeLast + "|" + state(future));
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        var field = Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        unsafe = (Unsafe) field.get(null);
        for (int i = 0; i < 9; i++) run("missing" + i, i);
        for (var name : List.of("ready", "success", "unavailable", "exception", "bad-center",
                "neighbor-proto", "cancel", "shared")) run(name, -1);
    }
}
