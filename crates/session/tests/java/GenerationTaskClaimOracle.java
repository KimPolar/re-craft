import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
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
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.chunk.status.ChunkStep;

public class GenerationTaskClaimOracle {
    static Field referenceCount;

    static class Holder extends GenerationChunkHolder {
        final List<CompletableFuture<?>> saveDependencies = new ArrayList<>();
        Holder(ChunkPos position) { super(position); }
        @Override public int getTicketLevel() { return 33; }
        @Override public int getQueueLevel() { return 33; }
        @Override protected void addSaveDependency(CompletableFuture<?> future) {
            saveDependencies.add(future);
        }
        int references() {
            try { return ((AtomicInteger)referenceCount.get(this)).get(); }
            catch (ReflectiveOperationException error) { throw new RuntimeException(error); }
        }
    }

    static class MapView implements GeneratingChunkMap {
        final LinkedHashMap<Long, Holder> holders = new LinkedHashMap<>();
        final List<ChunkPos> acquired = new ArrayList<>();
        @Override public GenerationChunkHolder acquireGeneration(long key) {
            Holder holder = holders.computeIfAbsent(key, ignored -> new Holder(ChunkPos.unpack(key)));
            holder.increaseGenerationRefCount();
            acquired.add(holder.getPos());
            return holder;
        }
        @Override public void releaseGeneration(GenerationChunkHolder holder) {
            holder.decreaseGenerationRefCount();
        }
        @Override public CompletableFuture<ChunkAccess> applyStep(
                GenerationChunkHolder holder, ChunkStep step,
                StaticCache2D<GenerationChunkHolder> cache) {
            throw new AssertionError("cancelled task must not schedule a layer");
        }
        @Override public ChunkGenerationTask scheduleGenerationTask(ChunkStatus status, ChunkPos pos) {
            throw new AssertionError("nested task was not expected");
        }
        @Override public void runGenerationTasks() {}
        Holder at(int x, int z) { return holders.get(ChunkPos.pack(x, z)); }
    }

    static void cancel(ChunkGenerationTask task) {
        task.markForCancellation();
        if (task.runUntilWait() != null) throw new AssertionError("unexpected pending work");
    }

    public static void main(String[] args) throws Exception {
        var output = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        System.setOut(output);
        referenceCount = GenerationChunkHolder.class.getDeclaredField("generationRefCount");
        referenceCount.setAccessible(true);
        System.out.println("BEGIN_RESULT");
        for (ChunkStatus status : ChunkStatus.getStatusList()) {
            MapView map = new MapView();
            ChunkGenerationTask task = ChunkGenerationTask.create(map, status, new ChunkPos(0, 0));
            ChunkPos first = map.acquired.getFirst();
            ChunkPos last = map.acquired.getLast();
            boolean claimed = map.holders.values().stream().allMatch(holder ->
                    holder.references() == 1 && holder.saveDependencies.size() == 1
                            && !holder.saveDependencies.getFirst().isDone());
            cancel(task);
            boolean released = map.holders.values().stream().allMatch(holder ->
                    holder.references() == 0 && holder.saveDependencies.getFirst().isDone());
            System.out.println(status.getName() + "|" + map.acquired.size() + "|"
                    + first.x() + "," + first.z() + "|" + last.x() + "," + last.z()
                    + "|" + claimed + "|" + released);
        }
        MapView map = new MapView();
        ChunkGenerationTask left = ChunkGenerationTask.create(map, ChunkStatus.FULL, new ChunkPos(0, 0));
        ChunkGenerationTask right = ChunkGenerationTask.create(map, ChunkStatus.FULL, new ChunkPos(1, 0));
        System.out.print("overlap|" + map.holders.size() + "|" + map.at(0, 0).references()
                + "|" + map.at(-11, 0).references() + "|" + map.at(12, 0).references());
        cancel(left);
        System.out.print("|" + map.at(0, 0).references() + "|" + map.at(-11, 0).references()
                + "|" + map.at(12, 0).references());
        cancel(right);
        System.out.println("|" + map.at(0, 0).references() + "|" + map.at(12, 0).references());
        System.out.println("END_RESULT");
    }
}
