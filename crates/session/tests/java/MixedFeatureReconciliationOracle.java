import java.util.*;
import java.lang.reflect.Proxy;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.*;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.OreFeature;
import net.minecraft.world.level.levelgen.feature.BlockReplacement;
import net.minecraft.world.level.levelgen.structure.templatesystem.BlockMatchTest;

public class MixedFeatureReconciliationOracle {
    static PalettedContainerFactory factory;
    static final Heightmap.Types[] FINAL = {
        Heightmap.Types.WORLD_SURFACE, Heightmap.Types.OCEAN_FLOOR,
        Heightmap.Types.MOTION_BLOCKING, Heightmap.Types.MOTION_BLOCKING_NO_LEAVES
    };

    static class FakeLight extends ThreadedLevelLightEngine {
        int checks;
        int sectionUpdates;
        FakeLight() { super(null, null, false, null, null); }
        @Override public void checkBlock(BlockPos pos) { checks++; }
        @Override public void updateSectionStatus(SectionPos pos, boolean empty) { sectionUpdates++; }
    }
    static class FakeCache extends ServerChunkCache {
        FakeLight light;
        FakeCache() { super(null, null, null, null, null, null, 0, 0, false, null); }
        @Override public ThreadedLevelLightEngine getLightEngine() { return light; }
        @Override public void onSectionEmptinessChanged(int x, int y, int z, boolean empty) { }
    }
    static class TestLevel extends ServerLevel {
        FakeCache cache;
        TestLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
        @Override public PalettedContainerFactory palettedContainerFactory() { return factory; }
        @Override public ServerChunkCache getChunkSource() { return cache; }
    }
    static class TracingSection extends LevelChunkSection {
        final int chunkX;
        final List<String> writes;
        TracingSection(int chunkX, List<String> writes) { super(factory); this.chunkX = chunkX; this.writes = writes; }
        void copyFrom(LevelChunkSection source) {
            for (int y = 0; y < 16; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
                super.setBlockState(x, y, z, source.getBlockState(x, y, z), false);
        }
        @Override public BlockState setBlockState(int x, int y, int z, BlockState state, boolean lock) {
            var previous = super.setBlockState(x, y, z, state, lock);
            if (previous != state) writes.add((chunkX * 16 + x) + "," + y + "," + z);
            return previous;
        }
    }
    static ProtoChunk proto(int x, int height) {
        var chunk = new ProtoChunk(new ChunkPos(x, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        chunk.setPersistedStatus(ChunkStatus.TERRAIN);
        for (int y = 0; y < height; y++) for (int z = 0; z < 16; z++) for (int bx = 0; bx < 16; bx++)
            chunk.getSection(0).setBlockState(bx, y, z, Blocks.STONE.defaultBlockState(), false);
        Heightmap.primeHeightmaps(chunk, EnumSet.copyOf(Arrays.asList(FINAL)));
        return chunk;
    }
    static String name(BlockState state) {
        return BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString();
    }
    static String transition(String operation, BlockState before, BlockState after) {
        return operation + ":" + name(before) + ">" + name(after);
    }
    static String heights(LevelChunk chunk) {
        var values = new ArrayList<String>();
        for (var kind : FINAL) values.add(Integer.toString(chunk.getHeight(kind, 0, 0) + 1));
        return String.join(",", values);
    }
    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        bind.invoke(Blocks.STONE.builtInRegistryHolder(), List.of(
            BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP, BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP_NO_LEAVES));
        bind.invoke(Blocks.ANCIENT_DEBRIS.builtInRegistryHolder(), List.of());
        bind.invoke(Blocks.DIAMOND_ORE.builtInRegistryHolder(), List.of());
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var biome = Holder.direct((Biome) unsafe.allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var level = (TestLevel) unsafe.allocateInstance(TestLevel.class);
        level.cache = (FakeCache) unsafe.allocateInstance(FakeCache.class);
        level.cache.light = (FakeLight) unsafe.allocateInstance(FakeLight.class);
        var full = new LevelChunk(level, proto(0, 8), null);
        var neighbor = proto(1, 16);
        var stone = Blocks.STONE.defaultBlockState();
        var diamond = Blocks.DIAMOND_ORE.defaultBlockState();
        var debris = Blocks.ANCIENT_DEBRIS.defaultBlockState();
        var history = new ArrayList<String>();
        history.add(transition("postprocessing", full.setBlockState(new BlockPos(0, 10, 0), stone, 2), stone));
        history.add(transition("full", full.getSection(0).setBlockState(0, 10, 0, diamond, false), diamond));
        history.add(transition("proto", neighbor.getSection(0).setBlockState(0, 7, 0, diamond, false), diamond));
        history.add(transition("proto", neighbor.getSection(0).setBlockState(0, 7, 0, debris, false), debris));
        var lines = new ArrayList<String>();
        lines.add("mixed_history " + String.join(";", history));
        lines.add("mixed_first " + name(full.getBlockState(new BlockPos(0, 10, 0))) + " "
            + name(neighbor.getBlockState(new BlockPos(16, 7, 0))));
        full.getSection(0).setBlockState(0, 10, 0, stone, false);
        neighbor.getSection(0).setBlockState(0, 7, 0, diamond, false);
        lines.add("mixed_second " + name(full.getBlockState(new BlockPos(0, 10, 0))) + " "
            + name(neighbor.getBlockState(new BlockPos(16, 7, 0))));
        var converted = new LevelChunk(level, neighbor, null);
        var previous = converted.getSection(0).setBlockState(0, 7, 0, stone, false);
        lines.add("mixed_converted " + name(previous) + ">" + name(stone) + " "
            + name(full.getBlockState(new BlockPos(0, 10, 0))) + " "
            + name(converted.getBlockState(new BlockPos(16, 7, 0))));
        lines.add("mixed_heights " + heights(full) + " " + heights(converted));
        var oreFull = new LevelChunk(level, proto(0, 8), null);
        var oreProto = proto(1, 8);
        var oreWrites = new ArrayList<String>();
        var fullSection = new TracingSection(0, oreWrites);
        fullSection.copyFrom(oreFull.getSection(0));
        oreFull.getSections()[0] = fullSection;
        var protoSection = new TracingSection(1, oreWrites);
        protoSection.copyFrom(oreProto.getSection(0));
        oreProto.getSections()[0] = protoSection;
        var generationLevel = (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
            new Class[] { WorldGenLevel.class }, (object, method, values) -> switch (method.getName()) {
                case "getHeight" -> {
                    if (values == null || values.length == 0) yield 16;
                    int x = (int) values[1], z = (int) values[2];
                    ChunkAccess chunk = x < 16 ? oreFull : oreProto;
                    if (x < 0 || x >= 32 || z < 0 || z >= 16) throw new AssertionError("unexpected height " + x + "," + z);
                    yield chunk.getHeight((Heightmap.Types) values[0], x, z) + 1;
                }
                case "getMinY" -> 0;
                case "getSectionsCount" -> 1;
                case "getSectionIndex" -> Math.floorDiv((int) values[0], 16);
                case "isOutsideBuildHeight" -> (int) values[0] < 0 || (int) values[0] >= 16;
                case "ensureCanWrite" -> {
                    var pos = (BlockPos) values[0];
                    yield pos.getX() >= 0 && pos.getX() < 32 && pos.getZ() >= 0 && pos.getZ() < 16;
                }
                case "getChunk" -> {
                    int x = (int) values[0], z = (int) values[1];
                    if (z != 0 || (x != 0 && x != 1)) throw new AssertionError("unexpected chunk " + x + "," + z);
                    yield x == 0 ? oreFull : oreProto;
                }
                default -> throw new UnsupportedOperationException(method.getName());
            });
        var random = new WorldgenRandom(new XoroshiroRandomSource(123));
        var targets = List.of(new BlockReplacement(new BlockMatchTest(Blocks.STONE), diamond));
        level.cache.light.checks = 0;
        level.cache.light.sectionUpdates = 0;
        boolean placed = new OreFeature(targets, 33, 0.0f)
            .place(generationLevel, null, random, new BlockPos(15, 4, 8));
        var positions = new ArrayList<String>();
        for (int x = 0; x < 32; x++) for (int y = 0; y < 8; y++) for (int z = 0; z < 16; z++) {
            ChunkAccess chunk = x < 16 ? oreFull : oreProto;
            if (chunk.getBlockState(new BlockPos(x, y, z)).is(Blocks.DIAMOND_ORE))
                positions.add(x + "," + y + "," + z);
        }
        lines.add("mixed_ore " + placed + " " + random.nextLong() + " " + String.join(";", positions));
        lines.add("mixed_ore_order " + String.join(";", oreWrites));
        lines.add("mixed_ore_light " + (level.cache.light.checks != 0 || level.cache.light.sectionUpdates != 0));
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
