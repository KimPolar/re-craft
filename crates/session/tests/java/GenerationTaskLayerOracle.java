import java.lang.reflect.Field;
import java.util.HashMap;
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
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.chunk.status.ChunkStep;
import sun.misc.Unsafe;

public class GenerationTaskLayerOracle {
    static Field referenceCount;
    static ChunkAccess proto;

    static class Holder extends GenerationChunkHolder {
        int level = 33;
        Holder(ChunkPos position) { super(position); updateHighestAllowedStatus(null); }
        @Override public int getTicketLevel() { return level; }
        @Override public int getQueueLevel() { return level; }
        @Override protected void addSaveDependency(CompletableFuture<?> future) {}
        void level(int next) { level = next; updateHighestAllowedStatus(null); }
        int references() {
            try { return ((AtomicInteger)referenceCount.get(this)).get(); }
            catch (ReflectiveOperationException error) { throw new RuntimeException(error); }
        }
    }

    static class MapView implements GeneratingChunkMap {
        final HashMap<Long, Holder> holders = new HashMap<>();
        final CompletableFuture<ChunkAccess> operation = new CompletableFuture<>();
        int started;
        @Override public GenerationChunkHolder acquireGeneration(long key) {
            Holder holder = holders.computeIfAbsent(key, ignored -> new Holder(ChunkPos.unpack(key)));
            holder.increaseGenerationRefCount();
            return holder;
        }
        @Override public void releaseGeneration(GenerationChunkHolder holder) {
            holder.decreaseGenerationRefCount();
        }
        @Override public CompletableFuture<ChunkAccess> applyStep(
                GenerationChunkHolder holder, ChunkStep step,
                StaticCache2D<GenerationChunkHolder> cache) {
            if (step.targetStatus() != ChunkStatus.EMPTY) throw new AssertionError("unexpected stage");
            started++;
            return operation;
        }
        @Override public ChunkGenerationTask scheduleGenerationTask(ChunkStatus status, ChunkPos pos) {
            throw new AssertionError("nested task was not expected");
        }
        @Override public void runGenerationTasks() {}
        Holder center() { return holders.get(ChunkPos.pack(0, 0)); }
    }

    static void scenario(boolean demote) {
        MapView map = new MapView();
        ChunkPos center = new ChunkPos(0, 0);
        ChunkGenerationTask first = ChunkGenerationTask.create(map, ChunkStatus.EMPTY, center);
        CompletableFuture<?> firstWait = first.runUntilWait();
        ChunkGenerationTask second = ChunkGenerationTask.create(map, ChunkStatus.STRUCTURE_STARTS, center);
        first.markForCancellation();
        CompletableFuture<?> secondWait = second.runUntilWait();
        if (firstWait == null || secondWait == null) throw new AssertionError("both tasks must wait");
        if (demote) map.center().level(45);
        first.markForCancellation();
        second.markForCancellation();
        boolean firstDone = firstWait.isDone();
        boolean secondDone = secondWait.isDone();
        boolean secondStopped = second.runUntilWait() == null;
        int afterSecond = map.center().references();
        boolean firstStillWaiting = first.runUntilWait() != null;
        map.operation.complete(proto);
        boolean secondFinished = secondStopped || second.runUntilWait() == null;
        int afterSecondFinished = map.center().references();
        boolean firstFinished = first.runUntilWait() == null;
        System.out.println((demote ? "demote" : "cancel") + "|" + map.started
                + "|" + (firstWait != secondWait) + "|" + firstDone + "|" + secondDone
                + "|" + secondStopped + "|" + afterSecond + "|" + firstStillWaiting
                + "|" + secondFinished + "|" + afterSecondFinished + "|" + firstFinished
                + "|" + map.center().references());
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        referenceCount = GenerationChunkHolder.class.getDeclaredField("generationRefCount");
        referenceCount.setAccessible(true);
        Field unsafeField = Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        proto = (ChunkAccess)((Unsafe)unsafeField.get(null)).allocateInstance(ProtoChunk.class);
        System.out.println("BEGIN_RESULT");
        scenario(false);
        scenario(true);
        System.out.println("END_RESULT");
    }
}
