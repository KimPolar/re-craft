import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.core.BlockPos;
import net.minecraft.core.SectionPos;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.chunk.DataLayer;
import net.minecraft.world.level.lighting.LevelLightEngine;

public class SharedSavedLightBatchOracle extends StreamedSavedLightOracle {
    static void queueSaved(SharedSavedLightBatchOracle world, LevelLightEngine engine,
                           int x, boolean sky, int pattern) {
        var pos = new ChunkPos(x, 0);
        var chunk = world.new TestChunk(x, 0);
        world.chunks.put(pos, chunk);
        world.blocks.put(new BlockPos(x * 16, 1, 0), Blocks.STONE.defaultBlockState());
        chunk.sources.update(chunk, 0, 1, 0);
        engine.retainData(pos, true);
        engine.queueSectionData(LightLayer.BLOCK, SectionPos.of(x, 0, 0),
            new DataLayer(QueuedSectionLightOracle.bytes(pattern)));
        if (sky) engine.queueSectionData(LightLayer.SKY, SectionPos.of(x, 0, 0),
            new DataLayer(QueuedSectionLightOracle.bytes(2)));
        engine.queueSectionData(LightLayer.BLOCK, SectionPos.of(x, 2, 0),
            new DataLayer(QueuedSectionLightOracle.bytes(3)));
    }
    public static void main(String[] args) throws Exception {
        QueuedSectionLightOracle.OUT.flush();
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        int index = 0;
        for (boolean sky : new boolean[]{false, true}) {
            var world = new SharedSavedLightBatchOracle();
            var engine = new LevelLightEngine(world, true, sky);
            load(world, engine, -1, sky, false, 1);
            queueSaved(world, engine, 0, sky, 1);
            queueSaved(world, engine, 1, sky, 3);
            for (int x : new int[]{0, 1})
                engine.updateSectionStatus(SectionPos.of(x, 0, 0), false);
            engine.runLightUpdates();
            for (int x : new int[]{0, 1}) {
                var pos = new ChunkPos(x, 0);
                engine.setLightEnabled(pos, true);
                engine.retainData(pos, false);
            }
            engine.runLightUpdates();
            QueuedSectionLightOracle.capture(engine, true, sky, "active_" + index++);
        }
    }
}
