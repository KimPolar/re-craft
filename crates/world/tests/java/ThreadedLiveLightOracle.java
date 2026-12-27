import java.lang.reflect.Method;
import java.util.Arrays;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.SectionPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ThreadedLevelLightEngine;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.DataLayer;

// Observe actual threaded pre/post tasks and their common light update.
public class ThreadedLiveLightOracle extends SavedLiveLightOracle {
    static Method method(String name, Class<?>... types) throws Exception {
        var method = ThreadedLevelLightEngine.class.getDeclaredMethod(name, types);
        method.setAccessible(true);
        return method;
    }
    static void call(Method method, Object receiver, Object... args) {
        try { method.invoke(receiver, args); }
        catch (ReflectiveOperationException error) { throw new RuntimeException(error); }
    }
    static void capture(ThreadedLevelLightEngine engine, boolean sky, String name) {
        try { QueuedSectionLightOracle.capture(engine, true, sky, name); }
        catch (Exception error) { throw new RuntimeException(error); }
    }
    void put(BlockPos position, BlockState state) {
        blocks.put(position, state);
        var chunk = chunks.get(new ChunkPos(Math.floorDiv(position.getX(), 16),
                                            Math.floorDiv(position.getZ(), 16)));
        chunk.sources.update(chunk, Math.floorMod(position.getX(), 16),
                             position.getY(), Math.floorMod(position.getZ(), 16));
    }
    public static void main(String[] args) throws Exception {
        QueuedSectionLightOracle.OUT.flush();
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var options = Arrays.asList(args);
        boolean sky = !options.contains("no-sky"), saved = !options.contains("no-saved");
        var world = new ThreadedLiveLightOracle();
        for (int x = -3; x <= 3; x++) for (int z = -3; z <= 3; z++) {
            var position = new ChunkPos(x, z);
            var chunk = world.new TestChunk(x, z);
            world.chunks.put(position, chunk);
            world.put(new BlockPos(x * 16, 1, z * 16), Blocks.STONE.defaultBlockState());
        }
        var engine = new ThreadedLevelLightEngine(world, null, sky, null, null);
        var taskType = Class.forName("net.minecraft.server.level.ThreadedLevelLightEngine$TaskType");
        Object pre = taskType.getEnumConstants()[0], post = taskType.getEnumConstants()[1];
        if (!((Enum<?>)pre).name().equals("PRE_UPDATE") || !((Enum<?>)post).name().equals("POST_UPDATE"))
            throw new AssertionError("unexpected task types");
        var add = method("lambda$addTask$0", taskType, Runnable.class);
        var update = method("runUpdate");
        var retain = method("lambda$retainData$1", ChunkPos.class, boolean.class);
        var savedData = method("lambda$queueSectionData$1", LightLayer.class, SectionPos.class, DataLayer.class);
        var section = method("lambda$updateSectionStatus$1", SectionPos.class, boolean.class);
        var check = method("lambda$checkBlock$0", BlockPos.class);
        var initialize = method("lambda$initializeLight$2", ChunkPos.class, boolean.class, ChunkAccess.class);
        var center = new ChunkPos(0, 0);
        if (saved) {
            call(add, engine, pre, (Runnable)() -> call(retain, engine, center, true));
            call(add, engine, pre, (Runnable)() -> call(retain, engine, new ChunkPos(-1, 0), true));
            call(add, engine, pre, (Runnable)() -> call(savedData, engine, LightLayer.BLOCK,
                SectionPos.of(0, 0, 0), new DataLayer(QueuedSectionLightOracle.bytes(0))));
            if (sky) {
                call(add, engine, pre, (Runnable)() -> call(savedData, engine, LightLayer.SKY,
                    SectionPos.of(0, 0, 0), new DataLayer(QueuedSectionLightOracle.bytes(2))));
                call(add, engine, pre, (Runnable)() -> call(savedData, engine, LightLayer.SKY,
                    SectionPos.of(0, 2, 0), new DataLayer(QueuedSectionLightOracle.bytes(1))));
            }
        }
        for (int x = -2; x <= 2; x++) for (int z = -2; z <= 2; z++) {
            var pos = SectionPos.of(x, 0, z);
            call(add, engine, pre, (Runnable)() -> call(section, engine, pos, false));
        }
        call(add, engine, post, (Runnable)() -> call(initialize, engine, center, true, null));
        call(update, engine);
        call(update, engine);
        capture(engine, sky, "initial");

        var a = new BlockPos(8, 20, 8);
        var b = new BlockPos(9, 20, 8);
        var c = new BlockPos(15, 20, 8);
        var upper = SectionPos.of(0, 1, 0);
        world.put(a, Blocks.TORCH.defaultBlockState());
        world.put(b, Blocks.TORCH.defaultBlockState());
        world.put(c, Blocks.STONE.defaultBlockState());
        call(add, engine, post, (Runnable)() -> capture(engine, sky, "first-before"));
        call(add, engine, pre, (Runnable)() -> call(check, engine, a));
        if (saved) call(add, engine, pre, (Runnable)() -> call(savedData, engine, LightLayer.BLOCK,
            SectionPos.of(0, 0, 0), new DataLayer(QueuedSectionLightOracle.bytes(0))));
        call(add, engine, pre, (Runnable)() -> call(section, engine, upper, false));
        call(add, engine, pre, (Runnable)() -> call(check, engine, b));
        call(add, engine, pre, (Runnable)() -> call(check, engine, c));
        call(add, engine, pre, (Runnable)() -> call(check, engine, a));
        call(add, engine, post, (Runnable)() -> capture(engine, sky, "first-after"));
        call(update, engine);

        world.put(a, Blocks.AIR.defaultBlockState());
        world.put(b, Blocks.STONE.defaultBlockState());
        world.put(c, Blocks.AIR.defaultBlockState());
        call(add, engine, pre, (Runnable)() -> call(check, engine, c));
        call(add, engine, post, (Runnable)() -> capture(engine, sky, "second"));
        call(add, engine, pre, (Runnable)() -> call(check, engine, a));
        call(add, engine, pre, (Runnable)() -> call(check, engine, b));
        call(add, engine, pre, (Runnable)() -> call(check, engine, a));
        call(update, engine);

        world.put(b, Blocks.AIR.defaultBlockState());
        call(add, engine, pre, (Runnable)() -> call(section, engine, upper, true));
        call(add, engine, pre, (Runnable)() -> call(check, engine, b));
        world.put(b, Blocks.TORCH.defaultBlockState());
        call(add, engine, pre, (Runnable)() -> call(section, engine, upper, false));
        call(add, engine, pre, (Runnable)() -> call(check, engine, b));
        world.put(b, Blocks.AIR.defaultBlockState());
        call(add, engine, pre, (Runnable)() -> call(section, engine, upper, true));
        call(add, engine, pre, (Runnable)() -> call(check, engine, b));
        call(add, engine, post, (Runnable)() -> capture(engine, sky, "third"));
        call(update, engine);

        world.put(a, Blocks.TORCH.defaultBlockState());
        call(add, engine, pre, (Runnable)() -> call(check, engine, a));
        call(add, engine, pre, (Runnable)() -> call(section, engine, upper, false));
        for (int i = 0; i < 997; i++) call(add, engine, pre, (Runnable)() -> {});
        call(add, engine, post, (Runnable)() -> capture(engine, sky, "automatic"));
    }
}
