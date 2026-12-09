import java.util.HashMap;
import java.util.HexFormat;
import java.util.Map;
import java.util.function.BiConsumer;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.SectionPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ThreadedLevelLightEngine;
import net.minecraft.core.Holder;
import net.minecraft.core.IdMapper;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.BlockGetter;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.LiquidBlock;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.LightChunk;
import net.minecraft.world.level.chunk.LightChunkGetter;
import net.minecraft.world.level.chunk.DataLayer;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.Strategy;
import net.minecraft.world.level.chunk.UpgradeData;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.lighting.ChunkSkyLightSources;
import net.minecraft.world.level.lighting.LayerLightSectionStorage;
import net.minecraft.world.level.lighting.LevelLightEngine;
import net.minecraft.world.level.lighting.LightEngine;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.Heightmap;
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

    // Delegate the actual LevelChunk callbacks to the oracle's real light
    // engine while avoiding construction of an unrelated running server.
    static class FeatureLight extends ThreadedLevelLightEngine {
        LevelLightEngine engine;
        int checks, statuses;
        FeatureLight() { super(null, null, false, null, null); }
        @Override public void checkBlock(BlockPos pos) { checks++; engine.checkBlock(pos); }
        @Override public void updateSectionStatus(SectionPos pos, boolean empty) {
            statuses++; engine.updateSectionStatus(pos, empty);
        }
    }
    static class FeatureCache extends ServerChunkCache {
        FeatureLight light;
        FeatureCache() { super(null, null, null, null, null, null, 0, 0, false, null); }
        @Override public ThreadedLevelLightEngine getLightEngine() { return light; }
        @Override public void onSectionEmptinessChanged(int x, int y, int z, boolean empty) { }
    }
    static class FeatureLevel extends ServerLevel {
        FeatureCache cache;
        PalettedContainerFactory factory;
        FeatureLevel() { super(null, null, null, null, null, null, false, 0L, java.util.List.of(), false); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
        @Override public PalettedContainerFactory palettedContainerFactory() { return factory; }
        @Override public ServerChunkCache getChunkSource() { return cache; }
    }
    record FeatureChunk(LevelChunk chunk, FeatureLight light) { }
    static FeatureChunk featureChunk(LevelLightEngine engine, boolean support) throws Exception {
        var f = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        f.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) f.get(null);
        var biome = Holder.direct((Biome) unsafe.allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        var factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var level = (FeatureLevel) unsafe.allocateInstance(FeatureLevel.class);
        level.factory = factory;
        level.cache = (FeatureCache) unsafe.allocateInstance(FeatureCache.class);
        level.cache.light = (FeatureLight) unsafe.allocateInstance(FeatureLight.class);
        level.cache.light.engine = engine;
        var proto = new ProtoChunk(new ChunkPos(1, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        proto.setPersistedStatus(ChunkStatus.TERRAIN);
        if (support) proto.getSection(0).setBlockState(0, 7, 8, Blocks.STONE.defaultBlockState(), false);
        Heightmap.primeHeightmaps(proto, java.util.EnumSet.of(Heightmap.Types.WORLD_SURFACE,
            Heightmap.Types.OCEAN_FLOOR, Heightmap.Types.MOTION_BLOCKING,
            Heightmap.Types.MOTION_BLOCKING_NO_LEAVES));
        return new FeatureChunk(new LevelChunk(level, proto, null), level.cache.light);
    }

    static void sampleFeature(GeneratedTorchSectionLightOracle world, LevelLightEngine engine,
                              BlockPos pos, String label, FeatureChunk full, boolean commit) {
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
                    writes[0]++;
                    if (commit) {
                        var target = (BlockPos) args[0];
                        var state = (BlockState) args[1];
                        if (full.chunk().setBlockState(target, state, (int) args[2]) == null)
                            throw new AssertionError("LevelChunk did not change");
                        world.blocks.put(target, state);
                        var chunk = world.chunks.get(new ChunkPos(
                            Math.floorDiv(target.getX(), 16), Math.floorDiv(target.getZ(), 16)));
                        chunk.sources.update(chunk, target.getX(), target.getY(), target.getZ());
                    }
                    return true;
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
        boolean write = options.contains("write");
        boolean emptyEast = options.contains("empty-east");
        boolean feature = options.contains("feature") || write;
        var world = new GeneratedTorchSectionLightOracle();
        for (int x = -3; x <= 3; x++) for (int z = -3; z <= 3; z++)
            world.chunks.put(new ChunkPos(x, z), world.new TestChunk(x, z));
        var pos = new BlockPos(feature ? 15 : 8, 8, 8);
        world.blocks.put(pos, Blocks.TORCH.defaultBlockState());
        if (feature && !emptyEast) {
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
        if (feature && !emptyEast) engine.updateSectionStatus(SectionPos.of(1, 0, 0), false);
        drain(engine);
        engine.propagateLightSources(new ChunkPos(0, 0));
        drain(engine);
        if (feature) {
            engine.propagateLightSources(new ChunkPos(1, 0));
            drain(engine);
            var bind = net.minecraft.core.Holder.Reference.class.getDeclaredMethod("bindTags", java.util.Collection.class);
            bind.setAccessible(true);
            bind.invoke(Blocks.STONE.builtInRegistryHolder(), java.util.List.of(
                BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP, BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP_NO_LEAVES));
            bind.invoke(Blocks.AIR.builtInRegistryHolder(), java.util.List.of());
            bind.invoke(Blocks.BROWN_MUSHROOM.builtInRegistryHolder(), java.util.List.of());
            bind.invoke(Blocks.RED_MUSHROOM.builtInRegistryHolder(), java.util.List.of());
            var full = featureChunk(engine, !emptyEast);
            OUT.println("BEGIN_RESULT");
            if (write) {
                var mushroom = (options.contains("red") ? Blocks.RED_MUSHROOM : Blocks.BROWN_MUSHROOM)
                    .defaultBlockState();
                int count = options.contains("two") ? 2 : 1;
                for (int i = 0; i < count; i++) {
                    var target = pos.east().offset(i, 0, 0);
                    if (full.chunk().setBlockState(target, mushroom, 2) == null)
                        throw new AssertionError("LevelChunk did not change");
                    world.blocks.put(target, mushroom);
                    var chunk = world.chunks.get(new ChunkPos(1, 0));
                    chunk.sources.update(chunk, target.getX(), target.getY(), target.getZ());
                }
                OUT.printf("P %s %d %d",
                    net.minecraft.core.registries.BuiltInRegistries.BLOCK.getKey(mushroom.getBlock()),
                    full.light().checks, full.light().statuses);
                for (int x = 0; x <= 1; x++) {
                    for (var type : new Heightmap.Types[]{Heightmap.Types.WORLD_SURFACE,
                        Heightmap.Types.OCEAN_FLOOR, Heightmap.Types.MOTION_BLOCKING,
                        Heightmap.Types.MOTION_BLOCKING_NO_LEAVES}) {
                        OUT.print(" " + (full.chunk().getHeight(type, x, 8) + 1));
                    }
                }
                OUT.println();
                drain(engine);
                capture(engine, "write", sky);
                OUT.println("END_RESULT");
                return;
            }
            sampleFeature(world, engine, pos.east(), "before", full, false);
            world.blocks.remove(pos);
            engine.updateSectionStatus(SectionPos.of(pos), true);
            engine.checkBlock(pos);
            sampleFeature(world, engine, pos.east(), "pending", full, false);
            drain(engine);
            sampleFeature(world, engine, pos.east(), "drained", full, true);
            var result = world.getBlockState(pos.east());
            OUT.printf("P %s %s %d %d%n", result.is(Blocks.BROWN_MUSHROOM),
                net.minecraft.core.registries.BuiltInRegistries.BLOCK.getKey(result.getBlock()),
                full.light().checks, full.light().statuses);
            drain(engine);
            capture(engine, "mushroom", sky);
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
