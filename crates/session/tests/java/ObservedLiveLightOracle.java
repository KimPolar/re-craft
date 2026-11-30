import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.SectionPos;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.CaveVines;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.BlockStateProperties;
import net.minecraft.world.level.chunk.DataLayer;
import net.minecraft.world.level.lighting.LevelLightEngine;
import net.minecraft.world.level.lighting.LightEngine;

// Record actual section updates and checkBlock calls at explicit drain boundaries.
public class ObservedLiveLightOracle extends SavedLiveLightOracle {
    public static void main(String[] args) throws Exception {
        QueuedSectionLightOracle.OUT.flush();
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        run(true);
        run(false);
    }

    static void run(boolean sky) throws Exception {
        var world = new ObservedLiveLightOracle();
        for (int x = -3; x <= 3; x++) for (int z = -3; z <= 3; z++) {
            var chunk = world.new TestChunk(x, z);
            world.chunks.put(new ChunkPos(x, z), chunk);
            world.blocks.put(new BlockPos(x * 16, 1, z * 16), Blocks.STONE.defaultBlockState());
            chunk.sources.update(chunk, 0, 1, 0);
        }
        var engine = new LevelLightEngine(world, true, sky);
        engine.retainData(new ChunkPos(0, 0), true);
        engine.retainData(new ChunkPos(-1, 0), true);
        engine.queueSectionData(LightLayer.BLOCK, SectionPos.of(0, 0, 0),
            new DataLayer(QueuedSectionLightOracle.bytes(0)));
        if (sky) {
            engine.queueSectionData(LightLayer.SKY, SectionPos.of(0, 0, 0),
                new DataLayer(QueuedSectionLightOracle.bytes(2)));
            engine.queueSectionData(LightLayer.SKY, SectionPos.of(0, 2, 0),
                new DataLayer(QueuedSectionLightOracle.bytes(1)));
        }
        for (int x = -2; x <= 2; x++) for (int z = -2; z <= 2; z++)
            engine.updateSectionStatus(SectionPos.of(x, 0, z), false);
        drain(engine);
        engine.setLightEnabled(new ChunkPos(0, 0), true);
        engine.runLightUpdates();
        String name = sky ? "sky_" : "block_";
        QueuedSectionLightOracle.capture(engine, true, sky, name + "0");

        var air = Blocks.AIR.defaultBlockState();
        var glass = Blocks.GLASS.defaultBlockState();
        var stone = Blocks.STONE.defaultBlockState();
        var torch = Blocks.TORCH.defaultBlockState();
        var wallTorch = Blocks.WALL_TORCH.defaultBlockState()
            .setValue(BlockStateProperties.HORIZONTAL_FACING, Direction.EAST);
        var soulTorch = Blocks.SOUL_TORCH.defaultBlockState();
        var unlitRedstoneTorch = Blocks.REDSTONE_TORCH.defaultBlockState()
            .setValue(BlockStateProperties.LIT, false);
        var unlitLamp = Blocks.REDSTONE_LAMP.defaultBlockState()
            .setValue(BlockStateProperties.LIT, false);
        var litLamp = unlitLamp.setValue(BlockStateProperties.LIT, true);
        var berries = Blocks.CAVE_VINES_PLANT.defaultBlockState().setValue(CaveVines.BERRIES, true);
        BlockState[][] batches = {
            {glass}, {air}, {berries}, {air}, {stone}, {air},
            {glass, air, stone, berries, air, glass}, {air},
            {torch}, {wallTorch}, {soulTorch}, {unlitRedstoneTorch}, {air},
            {unlitLamp}, {litLamp}, {unlitLamp}, {air}
        };
        var pos = new BlockPos(8, 20, 8);
        boolean empty = true;
        for (int batch = 0; batch < batches.length; batch++) {
            for (var next : batches[batch]) {
                var old = world.getBlockState(pos);
                world.blocks.put(pos, next);
                boolean nextEmpty = next.isAir();
                if (empty != nextEmpty) engine.updateSectionStatus(SectionPos.of(0, 1, 0), nextEmpty);
                empty = nextEmpty;
                if (LightEngine.hasDifferentLightProperties(old, next)) {
                    var chunk = world.chunks.get(new ChunkPos(0, 0));
                    chunk.sources.update(chunk, 8, 20, 8);
                    engine.checkBlock(pos);
                }
            }
            drain(engine);
            QueuedSectionLightOracle.capture(engine, true, sky, name + (batch + 1));
        }
    }
}
