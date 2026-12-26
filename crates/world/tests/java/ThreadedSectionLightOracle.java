import java.lang.reflect.Method;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.atomic.AtomicInteger;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ThreadedLevelLightEngine;
import net.minecraft.core.BlockPos;
import net.minecraft.core.SectionPos;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.DataLayer;

public class ThreadedSectionLightOracle extends SavedLiveLightOracle {
    static Method method(String name, Class<?>... types) throws Exception {
        var method = ThreadedLevelLightEngine.class.getDeclaredMethod(name, types);
        method.setAccessible(true);
        return method;
    }
    static void call(Method method, Object receiver, Object... args) {
        try { method.invoke(receiver, args); }
        catch (ReflectiveOperationException e) { throw new RuntimeException(e); }
    }
    static void capture(ThreadedLevelLightEngine engine, String name) {
        try { QueuedSectionLightOracle.capture(engine, true, true, name); }
        catch (Exception e) { throw new RuntimeException(e); }
    }
    public static void main(String[] args) throws Exception {
        QueuedSectionLightOracle.OUT.flush();
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var world = new ThreadedSectionLightOracle();
        var engine = new ThreadedLevelLightEngine(world, null, true, null, null);
        var position = new ChunkPos(0, 0);
        var chunk = world.new TestChunk(0, 0);
        world.chunks.put(position, chunk);
        world.blocks.put(new BlockPos(0, 1, 0), Blocks.STONE.defaultBlockState());
        chunk.sources.update(chunk, 0, 1, 0);
        QueuedSectionLightOracle.OUT.println("Y " + chunk.sources.getHighestLowestSourceY());

        var taskType = Class.forName("net.minecraft.server.level.ThreadedLevelLightEngine$TaskType");
        var constants = taskType.getEnumConstants();
        Object pre = constants[0], post = constants[1];
        if (!((Enum<?>)pre).name().equals("PRE_UPDATE") || !((Enum<?>)post).name().equals("POST_UPDATE"))
            throw new AssertionError("unexpected light task types");
        var add = method("lambda$addTask$0", taskType, Runnable.class);
        var update = method("runUpdate");
        var retain = method("lambda$retainData$1", ChunkPos.class, boolean.class);
        var saved = method("lambda$queueSectionData$1", LightLayer.class, SectionPos.class, DataLayer.class);
        var section = method("lambda$updateSectionStatus$1", SectionPos.class, boolean.class);
        var initialize = method("lambda$initializeLight$2", ChunkPos.class, boolean.class, ChunkAccess.class);
        var sectionPos = SectionPos.of(0, 0, 0);
        CompletableFuture<?>[] future = new CompletableFuture<?>[1];
        call(add, engine, pre, (Runnable)() -> call(retain, engine, position, true));
        call(add, engine, post, (Runnable)() -> {
            QueuedSectionLightOracle.OUT.println("CALLBACK 101");
            QueuedSectionLightOracle.OUT.println("FUTURE before " + future[0].isDone());
            capture(engine, "before_callback");
        });
        call(add, engine, pre, (Runnable)() -> call(saved, engine, LightLayer.BLOCK,
            sectionPos, new DataLayer(QueuedSectionLightOracle.bytes(1))));
        call(add, engine, pre, (Runnable)() -> call(saved, engine, LightLayer.SKY,
            sectionPos, new DataLayer(QueuedSectionLightOracle.bytes(2))));
        future[0] = CompletableFuture.supplyAsync(() -> {
            call(initialize, engine, position, true, null);
            return null;
        }, task -> call(add, engine, post, task));
        future[0].thenRun(() -> {
            QueuedSectionLightOracle.OUT.println("CALLBACK 102");
        });
        call(add, engine, pre, (Runnable)() -> call(section, engine, sectionPos, false));
        call(add, engine, post, (Runnable)() -> {
            QueuedSectionLightOracle.OUT.println("CALLBACK 103");
            QueuedSectionLightOracle.OUT.println("FUTURE after " + future[0].isDone());
            capture(engine, "after_callback");
        });
        call(update, engine);
        call(add, engine, pre, (Runnable)() -> call(saved, engine, LightLayer.SKY,
            SectionPos.of(0, 1, 0), new DataLayer(QueuedSectionLightOracle.bytes(1))));
        call(add, engine, pre, (Runnable)() -> call(section, engine, SectionPos.of(1, 0, 0), false));
        call(add, engine, post, (Runnable)() -> {
            QueuedSectionLightOracle.OUT.println("CALLBACK 104");
            capture(engine, "during_next_callback");
        });
        call(update, engine);
        capture(engine, "after_next_update");

        var counter = new AtomicInteger();
        for (int i = 0; i < 999; i++) call(add, engine, pre, (Runnable)counter::incrementAndGet);
        QueuedSectionLightOracle.OUT.println("AUTO before " + counter.get());
        call(add, engine, post, (Runnable)() -> {
            counter.incrementAndGet();
            QueuedSectionLightOracle.OUT.println("CALLBACK 555");
        });
        QueuedSectionLightOracle.OUT.println("AUTO after " + counter.get());

        var unlitWorld = new ThreadedSectionLightOracle();
        var unlitEngine = new ThreadedLevelLightEngine(unlitWorld, null, true, null, null);
        var unlitChunk = unlitWorld.new TestChunk(0, 0);
        unlitWorld.chunks.put(position, unlitChunk);
        unlitWorld.blocks.put(new BlockPos(0, 1, 0), Blocks.STONE.defaultBlockState());
        unlitChunk.sources.update(unlitChunk, 0, 1, 0);
        call(add, unlitEngine, pre, (Runnable)() -> call(section, unlitEngine, sectionPos, false));
        var unlitFuture = CompletableFuture.supplyAsync(() -> {
            call(initialize, unlitEngine, position, false, null);
            return null;
        }, task -> call(add, unlitEngine, post, task));
        unlitFuture.thenRun(() -> {
            QueuedSectionLightOracle.OUT.println("CALLBACK 666");
            capture(unlitEngine, "unlit_callback");
        });
        call(update, unlitEngine);
        QueuedSectionLightOracle.OUT.println("FUTURE unlit " + unlitFuture.isDone());
        call(update, unlitEngine);
        capture(unlitEngine, "unlit_after_next");
    }
}
