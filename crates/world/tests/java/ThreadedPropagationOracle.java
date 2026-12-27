import java.util.Arrays;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.SectionPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ThreadedLevelLightEngine;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.chunk.DataLayer;

// Observe source activation mixed with section changes and pending checks.
public class ThreadedPropagationOracle extends ThreadedLiveLightOracle {
    public static void main(String[] args) throws Exception {
        QueuedSectionLightOracle.OUT.flush();
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var options = Arrays.asList(args);
        boolean sky = !options.contains("no-sky"), saved = !options.contains("no-saved");
        var world = new ThreadedPropagationOracle();
        for (int x = -3; x <= 3; x++) for (int z = -3; z <= 3; z++) {
            var pos = new ChunkPos(x, z);
            // ChunkAccess.findBlockLightSources scans sections in y/z/x order.
            var chunk = world.new TestChunk(x, z) {
                public void findBlockLightSources(java.util.function.BiConsumer<BlockPos, net.minecraft.world.level.block.state.BlockState> consumer) {
                    for (int sy = 0; sy < 2; sy++) for (int y = 0; y < 16; y++)
                        for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++) {
                            var pos = new BlockPos(this.x * 16 + x, sy * 16 + y, this.z * 16 + z);
                            var state = world.getBlockState(pos);
                            if (state.getLightEmission() > 0) consumer.accept(pos, state);
                        }
                }
            };
            world.chunks.put(pos, chunk);
            world.put(new BlockPos(x * 16, 1, z * 16), Blocks.STONE.defaultBlockState());
        }
        var a = new BlockPos(8, 20, 8);
        var b = new BlockPos(16, 20, 8);
        var c = new BlockPos(15, 20, 8);
        var d = new BlockPos(4, 5, 8);
        world.put(a, Blocks.TORCH.defaultBlockState());
        world.put(b, Blocks.TORCH.defaultBlockState());
        world.put(c, Blocks.STONE.defaultBlockState());
        world.put(d, Blocks.TORCH.defaultBlockState());
        var engine = new ThreadedLevelLightEngine(world, null, sky, null, null);
        var taskType = Class.forName("net.minecraft.server.level.ThreadedLevelLightEngine$TaskType");
        Object pre = taskType.getEnumConstants()[0], post = taskType.getEnumConstants()[1];
        var add = method("lambda$addTask$0", taskType, Runnable.class);
        var update = method("runUpdate");
        var section = method("lambda$updateSectionStatus$1", SectionPos.class, boolean.class);
        var check = method("lambda$checkBlock$0", BlockPos.class);
        var source = method("lambda$lightChunk$0", boolean.class, ChunkPos.class);
        var queued = method("lambda$queueSectionData$1", LightLayer.class, SectionPos.class, DataLayer.class);
        var retain = method("lambda$retainData$1", ChunkPos.class, boolean.class);
        var center = new ChunkPos(0, 0);
        var east = new ChunkPos(1, 0);
        if (saved) {
            call(add, engine, pre, (Runnable)() -> call(retain, engine, center, true));
            call(add, engine, pre, (Runnable)() -> call(queued, engine, LightLayer.BLOCK,
                SectionPos.of(0, 0, 0), new DataLayer(QueuedSectionLightOracle.bytes(0))));
            if (sky) call(add, engine, pre, (Runnable)() -> call(queued, engine, LightLayer.SKY,
                SectionPos.of(0, 0, 0), new DataLayer(QueuedSectionLightOracle.bytes(2))));
        }
        for (int x = -2; x <= 2; x++) for (int z = -2; z <= 2; z++) {
            var sectionPos = SectionPos.of(x, 0, z);
            call(add, engine, pre, (Runnable)() -> call(section, engine, sectionPos, false));
        }
        call(update, engine);
        capture(engine, sky, "initial");

        call(add, engine, post, (Runnable)() -> capture(engine, sky, "first-before"));
        call(add, engine, pre, (Runnable)() -> call(source, engine, false, center));
        if (saved && sky) call(add, engine, pre, (Runnable)() -> call(queued, engine, LightLayer.SKY,
            SectionPos.of(0, 2, 0), new DataLayer(QueuedSectionLightOracle.bytes(1))));
        call(add, engine, pre, (Runnable)() -> call(section, engine, SectionPos.of(0, 1, 0), false));
        call(add, engine, pre, (Runnable)() -> call(source, engine, false, center));
        call(add, engine, pre, (Runnable)() -> call(check, engine, a));
        call(add, engine, pre, (Runnable)() -> call(source, engine, false, east));
        call(add, engine, pre, (Runnable)() -> call(section, engine, SectionPos.of(1, 1, 0), false));
        call(add, engine, pre, (Runnable)() -> call(check, engine, b));
        call(add, engine, pre, (Runnable)() -> call(check, engine, c));
        call(add, engine, pre, (Runnable)() -> call(check, engine, a));
        call(add, engine, post, (Runnable)() -> capture(engine, sky, "first-after"));
        call(update, engine);

        world.put(a, Blocks.STONE.defaultBlockState());
        world.put(b, Blocks.AIR.defaultBlockState());
        call(add, engine, pre, (Runnable)() -> call(check, engine, a));
        call(add, engine, pre, (Runnable)() -> call(source, engine, false, east));
        call(add, engine, post, (Runnable)() -> capture(engine, sky, "second"));
        call(add, engine, pre, (Runnable)() -> call(check, engine, b));
        call(add, engine, pre, (Runnable)() -> call(section, engine, SectionPos.of(1, 1, 0), true));
        call(add, engine, pre, (Runnable)() -> call(source, engine, false, center));
        call(add, engine, pre, (Runnable)() -> call(check, engine, a));
        call(update, engine);

        call(add, engine, pre, (Runnable)() -> call(source, engine, false, center));
        call(add, engine, pre, (Runnable)() -> call(source, engine, false, center));
        for (int i = 0; i < 997; i++) call(add, engine, pre, (Runnable)() -> {});
        call(add, engine, post, (Runnable)() -> capture(engine, sky, "automatic"));
    }
}
