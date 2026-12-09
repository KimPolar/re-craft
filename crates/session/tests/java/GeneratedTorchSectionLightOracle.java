import java.util.HashMap;
import java.util.HexFormat;
import java.util.Map;
import java.util.function.BiConsumer;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.SectionPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.BlockGetter;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.LiquidBlock;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.LightChunk;
import net.minecraft.world.level.chunk.LightChunkGetter;
import net.minecraft.world.level.chunk.DataLayer;
import net.minecraft.world.level.lighting.ChunkSkyLightSources;
import net.minecraft.world.level.lighting.LayerLightSectionStorage;
import net.minecraft.world.level.lighting.LevelLightEngine;
import net.minecraft.world.level.lighting.LightEngine;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.SimpleBlockFeature;
import net.minecraft.world.level.levelgen.feature.stateproviders.BlockStateProvider;

// Compare the complete visible light storage before and after the last torch
// is removed from a section. All propagation is performed by Java 26.3.
public class GeneratedTorchSectionLightOracle implements LightChunkGetter, BlockGetter {
    static final java.io.PrintStream OUT = System.out;
    final Map<BlockPos, BlockState> blocks = new HashMap<>();
    final Map<ChunkPos, TestChunk> chunks = new HashMap<>();
    public int getMinY() { return 0; }
    public int getHeight() { return 16; }
    public BlockGetter getLevel() { return this; }
    public LightChunk getChunkForLighting(int x, int z) { return chunks.get(new ChunkPos(x, z)); }
    public void onLightUpdate(LightLayer layer, SectionPos pos) { }
    public BlockEntity getBlockEntity(BlockPos pos) { return null; }
    public BlockState getBlockState(BlockPos pos) { return blocks.getOrDefault(pos, Blocks.AIR.defaultBlockState()); }
    public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }

    class TestChunk implements LightChunk {
        final int x, z;
        final ChunkSkyLightSources sources = new ChunkSkyLightSources(GeneratedTorchSectionLightOracle.this);
        TestChunk(int x, int z) { this.x = x; this.z = z; }
        public int getMinY() { return 0; }
        public int getHeight() { return 16; }
        public BlockState getBlockState(BlockPos pos) {
            return GeneratedTorchSectionLightOracle.this.getBlockState(new BlockPos(
                x * 16 + Math.floorMod(pos.getX(), 16), pos.getY(), z * 16 + Math.floorMod(pos.getZ(), 16)));
        }
        public FluidState getFluidState(BlockPos pos) { return getBlockState(pos).getFluidState(); }
        public BlockEntity getBlockEntity(BlockPos pos) { return null; }
        public ChunkSkyLightSources getSkyLightSources() { return sources; }
        public void findBlockLightSources(BiConsumer<BlockPos, BlockState> consumer) {
            blocks.forEach((pos, state) -> {
                if (Math.floorDiv(pos.getX(), 16) == x && Math.floorDiv(pos.getZ(), 16) == z
                    && state.getLightEmission() > 0) consumer.accept(pos, state);
            });
        }
    }

    static void drain(LevelLightEngine engine) {
        while (engine.hasLightWork()) engine.runLightUpdates();
    }

    static void edit(GeneratedTorchSectionLightOracle world, LevelLightEngine engine,
                     BlockPos pos, BlockState state, Boolean nonempty, boolean check) {
        if (state == null) world.blocks.remove(pos); else world.blocks.put(pos, state);
        var chunk = world.chunks.get(new ChunkPos(0, 0));
        chunk.sources.update(chunk, pos.getX(), pos.getY(), pos.getZ());
        if (nonempty != null) engine.updateSectionStatus(SectionPos.of(pos), !nonempty);
        if (check) engine.checkBlock(pos);
    }

    static void sampleFeature(GeneratedTorchSectionLightOracle world, LevelLightEngine engine,
                              BlockPos pos, String label) {
        int[] reads = {0}, writes = {0};
        var level = (WorldGenLevel) java.lang.reflect.Proxy.newProxyInstance(
            WorldGenLevel.class.getClassLoader(), new Class[]{WorldGenLevel.class}, (proxy, method, args) -> {
                if (method.getName().equals("getBlockState")) return world.getBlockState((BlockPos) args[0]);
                if (method.getName().equals("getRawBrightness")) {
                    if ((int) args[1] != 0) throw new AssertionError("unexpected sky subtraction");
                    reads[0]++; return engine.getRawBrightness((BlockPos) args[0], 0);
                }
                if (method.getName().equals("setBlock")) {
                    if ((int) args[2] != 2) throw new AssertionError("unexpected feature flags");
                    writes[0]++; return true;
                }
                throw new UnsupportedOperationException(method.toString());
            });
        var feature = new SimpleBlockFeature(BlockStateProvider.of(Blocks.BROWN_MUSHROOM));
        boolean placed = feature.place(level, null, new WorldgenRandom(new XoroshiroRandomSource(33)), pos);
        OUT.printf("F %s %d %d %d %s %d %d%n", label,
            engine.getLayerListener(LightLayer.BLOCK).getLightValue(pos),
            engine.getLayerListener(LightLayer.SKY).getLightValue(pos),
            engine.getRawBrightness(pos, 0), placed, reads[0], writes[0]);
    }

    static void capture(LevelLightEngine engine, String stage, boolean sky) throws Exception {
        var storageField = LightEngine.class.getDeclaredField("storage");
        storageField.setAccessible(true);
        var visible = LayerLightSectionStorage.class.getDeclaredMethod("getDataLayer", long.class, boolean.class);
        visible.setAccessible(true);
        OUT.println("H " + stage);
        for (var layer : sky ? new LightLayer[]{LightLayer.BLOCK, LightLayer.SKY}
                             : new LightLayer[]{LightLayer.BLOCK}) {
            var listener = engine.getLayerListener(layer);
            var storage = storageField.get(listener);
            for (int x = -2; x <= 2; x++) for (int z = -2; z <= 2; z++) for (int y = -1; y <= 1; y++) {
                var pos = SectionPos.of(x, y, z);
                for (boolean queued : new boolean[]{false, true}) {
                    var data = queued ? listener.getDataLayerData(pos)
                        : (DataLayer) visible.invoke(storage, pos.asLong(), false);
                    String bytes = "-";
                    if (data != null) {
                        byte[] values = new byte[2048];
                        for (int index = 0; index < 4096; index++) {
                            int value = data.get(index & 15, (index >> 8) & 15, (index >> 4) & 15);
                            values[index / 2] |= (byte) (value << ((index & 1) * 4));
                        }
                        bytes = HexFormat.of().formatHex(values);
                    }
                    OUT.printf("L %s %s %d %d %d %s%n", queued ? "D" : "V",
                        layer == LightLayer.BLOCK ? "B" : "S", x, y, z, bytes);
                }
            }
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var options = java.util.Arrays.asList(args);
        boolean sky = !options.contains("no-sky");
        boolean saved = options.contains("saved");
        boolean feature = options.contains("feature");
        var world = new GeneratedTorchSectionLightOracle();
        for (int x = -3; x <= 3; x++) for (int z = -3; z <= 3; z++)
            world.chunks.put(new ChunkPos(x, z), world.new TestChunk(x, z));
        var pos = new BlockPos(feature ? 15 : 8, 8, 8);
        world.blocks.put(pos, Blocks.TORCH.defaultBlockState());
        if (feature) {
            world.blocks.put(pos.east().below(), Blocks.STONE.defaultBlockState());
            var east = world.chunks.get(new ChunkPos(1, 0));
            east.sources.update(east, 0, 7, 8);
        }
        var engine = new LevelLightEngine(world, true, sky);
        if (saved) {
            engine.retainData(new ChunkPos(0, 0), true);
            byte[] block = new byte[2048];
            byte[] skyData = new byte[2048];
            for (int index = 0; index < block.length; index++) {
                block[index] = (byte) (index * 17 + 41);
                skyData[index] = (byte) (index * 29 + 7);
            }
            engine.queueSectionData(LightLayer.BLOCK, SectionPos.of(0, 0, 0), new DataLayer(block));
            if (sky) engine.queueSectionData(LightLayer.SKY, SectionPos.of(0, 0, 0), new DataLayer(skyData));
        }
        engine.updateSectionStatus(SectionPos.of(0, 0, 0), false);
        if (feature) engine.updateSectionStatus(SectionPos.of(1, 0, 0), false);
        drain(engine);
        engine.propagateLightSources(new ChunkPos(0, 0));
        drain(engine);
        if (feature) {
            engine.propagateLightSources(new ChunkPos(1, 0));
            drain(engine);
            var bind = net.minecraft.core.Holder.Reference.class.getDeclaredMethod("bindTags", java.util.Collection.class);
            bind.setAccessible(true);
            bind.invoke(Blocks.STONE.builtInRegistryHolder(), java.util.List.of());
            OUT.println("BEGIN_RESULT");
            sampleFeature(world, engine, pos.east(), "before");
            world.blocks.remove(pos);
            engine.updateSectionStatus(SectionPos.of(pos), true);
            engine.checkBlock(pos);
            sampleFeature(world, engine, pos.east(), "pending");
            drain(engine);
            sampleFeature(world, engine, pos.east(), "drained");
            OUT.println("END_RESULT");
            return;
        }
        OUT.println("BEGIN_RESULT");
        capture(engine, "before", sky);
        world.blocks.remove(pos);
        engine.updateSectionStatus(SectionPos.of(pos), true);
        engine.checkBlock(pos);
        drain(engine);
        capture(engine, "after", sky);
        world.blocks.put(pos, Blocks.GLASS.defaultBlockState());
        engine.updateSectionStatus(SectionPos.of(pos), false);
        drain(engine);
        capture(engine, "glass", sky);
        world.blocks.remove(pos);
        engine.updateSectionStatus(SectionPos.of(pos), true);
        drain(engine);
        capture(engine, "empty", sky);
        world.blocks.put(pos, Blocks.TORCH.defaultBlockState());
        engine.updateSectionStatus(SectionPos.of(pos), false);
        engine.checkBlock(pos);
        drain(engine);
        capture(engine, "torch", sky);
        var water = Blocks.WATER.defaultBlockState().setValue(LiquidBlock.LEVEL, 1);
        edit(world, engine, pos, water, null, true);
        drain(engine);
        capture(engine, "water", sky);
        edit(world, engine, pos, null, false, true);
        drain(engine);
        capture(engine, "dry", sky);
        edit(world, engine, pos, Blocks.LAVA.defaultBlockState(), true, true);
        drain(engine);
        capture(engine, "lava", sky);
        edit(world, engine, pos, null, false, true);
        edit(world, engine, pos, water, true, true);
        drain(engine);
        capture(engine, "batched_water", sky);
        edit(world, engine, pos, null, false, true);
        edit(world, engine, pos, Blocks.GLASS.defaultBlockState(), true, false);
        drain(engine);
        capture(engine, "batched_glass", sky);
        OUT.println("END_RESULT");
    }
}
