import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.atomic.AtomicInteger;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkGenerationTask;
import net.minecraft.server.level.GeneratingChunkMap;
import net.minecraft.server.level.GenerationChunkHolder;
import net.minecraft.util.StaticCache2D;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.status.ChunkPyramid;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.chunk.status.ChunkStep;
import sun.misc.Unsafe;

public class GenerationTaskExecutionOracle {
    static Unsafe unsafe;
    static Field statusField;
    static Field referenceCount;

    static class Holder extends GenerationChunkHolder {
        final ProtoChunk chunk;
        Holder(ChunkPos pos, ChunkStatus persisted) {
            super(pos);
            try {
                chunk = (ProtoChunk)unsafe.allocateInstance(ProtoChunk.class);
                statusField.set(chunk, persisted);
            } catch (ReflectiveOperationException error) {
                throw new RuntimeException(error);
            }
            updateHighestAllowedStatus(null);
        }
        @Override public int getTicketLevel() { return 33; }
        @Override public int getQueueLevel() { return 33; }
        @Override protected void addSaveDependency(CompletableFuture<?> future) {}
        int references() {
            try { return ((AtomicInteger)referenceCount.get(this)).get(); }
            catch (ReflectiveOperationException error) { throw new RuntimeException(error); }
        }
    }

    static class MapView implements GeneratingChunkMap {
        final LinkedHashMap<Long, Holder> holders = new LinkedHashMap<>();
        final LinkedHashMap<Long, CompletableFuture<ChunkAccess>> pending = new LinkedHashMap<>();
        final ChunkStatus persisted;
        final boolean delayed;
        final int[] counts = new int[10];
        final int[] generated = new int[10];
        long digest = 17;
        int calls;
        MapView(ChunkStatus persisted, boolean delayed) {
            this.persisted = persisted;
            this.delayed = delayed;
        }
        @Override public GenerationChunkHolder acquireGeneration(long key) {
            Holder holder = holders.computeIfAbsent(key, ignored -> new Holder(ChunkPos.unpack(key), persisted));
            holder.increaseGenerationRefCount();
            return holder;
        }
        @Override public void releaseGeneration(GenerationChunkHolder holder) {
            holder.decreaseGenerationRefCount();
        }
        @Override public CompletableFuture<ChunkAccess> applyStep(
                GenerationChunkHolder raw, ChunkStep step,
                StaticCache2D<GenerationChunkHolder> cache) {
            Holder holder = (Holder)raw;
            ChunkStatus status = step.targetStatus();
            boolean generation = step == ChunkPyramid.GENERATION_PYRAMID.getStepTo(status)
                    && step != ChunkPyramid.LOADING_PYRAMID.getStepTo(status);
            counts[status.getIndex()]++;
            if (generation) generated[status.getIndex()]++;
            calls++;
            digest = digest * 31 + status.getIndex();
            digest = digest * 31 + (generation ? 1 : 0);
            digest = digest * 31 + holder.getPos().x();
            digest = digest * 31 + holder.getPos().z();
            if (delayed) {
                CompletableFuture<ChunkAccess> future = new CompletableFuture<>();
                pending.put(holder.getPos().pack(), future);
                return future;
            }
            return CompletableFuture.completedFuture(holder.chunk);
        }
        @Override public ChunkGenerationTask scheduleGenerationTask(ChunkStatus status, ChunkPos pos) {
            throw new AssertionError("nested task was not expected");
        }
        @Override public void runGenerationTasks() {}
        boolean allReleased() { return holders.values().stream().allMatch(holder -> holder.references() == 0); }
        void complete(long key) { pending.get(key).complete(holders.get(key).chunk); }
    }

    static String values(int[] values) {
        StringBuilder output = new StringBuilder();
        for (int i = 0; i < values.length; i++) {
            if (i != 0) output.append(',');
            output.append(values[i]);
        }
        return output.toString();
    }

    static void immediate(String label, ChunkStatus persisted) {
        MapView map = new MapView(persisted, false);
        ChunkGenerationTask task = ChunkGenerationTask.create(map, ChunkStatus.BIOMES, new ChunkPos(0, 0));
        if (task.runUntilWait() != null) throw new AssertionError("immediate task waited");
        System.out.println(label + "|" + map.calls + "|" + map.digest + "|" + values(map.counts)
                + "|" + values(map.generated) + "|" + map.holders.size() + "|" + map.allReleased());
    }

    static void asynchronous() {
        MapView map = new MapView(ChunkStatus.FULL, true);
        ChunkGenerationTask task = ChunkGenerationTask.create(map, ChunkStatus.LIGHT, new ChunkPos(0, 0));
        CompletableFuture<?> wait = task.runUntilWait();
        ArrayList<Long> keys = new ArrayList<>(map.pending.keySet());
        if (wait == null || keys.size() != 9) throw new AssertionError("initial layer did not wait");
        for (int i = 0; i < keys.size() - 1; i++) map.complete(keys.get(i));
        boolean reverseWait = task.runUntilWait() == wait;
        task.markForCancellation();
        boolean cancelWait = task.runUntilWait() == wait;
        boolean retained = map.holders.values().stream().allMatch(holder -> holder.references() == 1);
        map.complete(keys.getLast());
        boolean finished = task.runUntilWait() == null;
        System.out.println("async|" + map.calls + "|" + reverseWait + "|" + cancelWait
                + "|" + retained + "|" + finished + "|" + map.allReleased());
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        Field unsafeField = Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        unsafe = (Unsafe)unsafeField.get(null);
        statusField = ProtoChunk.class.getDeclaredField("status");
        statusField.setAccessible(true);
        referenceCount = GenerationChunkHolder.class.getDeclaredField("generationRefCount");
        referenceCount.setAccessible(true);
        System.out.println("BEGIN_RESULT");
        immediate("load", ChunkStatus.FULL);
        immediate("generate", ChunkStatus.EMPTY);
        asynchronous();
        System.out.println("END_RESULT");
    }
}
