import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.atomic.AtomicReference;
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

/** Observe one task's layer submissions, not the execution order of real workers. */
public final class ChunkGenerationLayerOracle {
    private static final class RecordingHolder extends GenerationChunkHolder {
        RecordingHolder(ChunkPos position, ChunkStatus layer) {
            super(position);
            try {
                Field allowed = GenerationChunkHolder.class.getDeclaredField("highestAllowedStatus");
                Field started = GenerationChunkHolder.class.getDeclaredField("startedWork");
                allowed.setAccessible(true);
                started.setAccessible(true);
                allowed.set(this, ChunkStatus.FULL);
                @SuppressWarnings("unchecked")
                var work = (AtomicReference<ChunkStatus>) started.get(this);
                work.set(layer == ChunkStatus.EMPTY ? null : layer.getParent());
            } catch (ReflectiveOperationException error) {
                throw new AssertionError(error);
            }
        }

        @Override public ChunkStatus getPersistedStatus() { return ChunkStatus.EMPTY; }
        @Override protected void addSaveDependency(CompletableFuture<?> ignored) { }
        @Override public int getTicketLevel() { return 0; }
        @Override public int getQueueLevel() { return 0; }

    }

    private static final class RecordingMap implements GeneratingChunkMap {
        final Map<Long, RecordingHolder> holders = new HashMap<>();
        final List<ChunkPos> submissions = new ArrayList<>();
        final List<CompletableFuture<ChunkAccess>> pending = new ArrayList<>();
        final ChunkStatus layer;
        boolean asynchronous;

        RecordingMap(ChunkStatus layer) { this.layer = layer; }
        @Override public GenerationChunkHolder acquireGeneration(long pos) {
            return holders.computeIfAbsent(pos, key -> new RecordingHolder(ChunkPos.unpack(key), layer));
        }
        @Override public void releaseGeneration(GenerationChunkHolder ignored) { }
        @Override public CompletableFuture<ChunkAccess> applyStep(
                GenerationChunkHolder holder, ChunkStep step,
                StaticCache2D<GenerationChunkHolder> cache) {
            submissions.add(holder.getPos());
            if (!asynchronous) return CompletableFuture.completedFuture(null);
            var future = new CompletableFuture<ChunkAccess>();
            pending.add(future);
            return future;
        }
        @Override public ChunkGenerationTask scheduleGenerationTask(ChunkStatus status, ChunkPos pos) {
            throw new AssertionError("unexpected nested task");
        }
        @Override public void runGenerationTasks() { }
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Method schedule = ChunkGenerationTask.class.getDeclaredMethod("scheduleLayer", ChunkStatus.class, boolean.class);
        Method wait = ChunkGenerationTask.class.getDeclaredMethod("waitForScheduledLayer");
        schedule.setAccessible(true);
        wait.setAccessible(true);
        var center = new ChunkPos(-3, 4);
        var statuses = ChunkStatus.getStatusList();
        out.println("BEGIN_RESULT");
        for (var target : statuses) {
            for (int i = 0; i <= target.getIndex(); i++) {
                var layer = statuses.get(i);
                var map = new RecordingMap(layer);
                var task = ChunkGenerationTask.create(map, target, center);
                schedule.invoke(task, layer, true);
                var line = new StringBuilder("L ").append(target.getIndex()).append(' ')
                        .append(layer.getIndex()).append(' ').append(map.submissions.size());
                for (var pos : map.submissions) line.append(' ').append(pos.x()).append(',').append(pos.z());
                out.println(line);
            }
        }

        var map = new RecordingMap(ChunkStatus.FEATURES);
        var task = ChunkGenerationTask.create(map, ChunkStatus.FULL, center);
        map.asynchronous = true;
        schedule.invoke(task, ChunkStatus.FEATURES, true);
        int count = map.pending.size();
        if (count < 2) throw new AssertionError("asynchronous test needs several chunks");
        Field scheduledField = ChunkGenerationTask.class.getDeclaredField("scheduledLayer");
        scheduledField.setAccessible(true);
        var scheduled = (List<?>) scheduledField.get(task);
        var last = scheduled.get(count - 1);
        boolean waitsForLast = wait.invoke(task) == last;
        map.pending.get(0).complete(null);
        boolean firstCanFinishEarly = wait.invoke(task) == last;
        for (int i = count - 1; i > 0; i--) map.pending.get(i).complete(null);
        boolean drainsCompletedLayer = wait.invoke(task) == null;
        out.println("W " + waitsForLast + " " + firstCanFinishEarly + " " + drainsCompletedLayer);
        out.println("END_RESULT");
    }
}
