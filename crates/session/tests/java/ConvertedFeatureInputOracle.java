import java.util.*;
import java.lang.reflect.Proxy;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ThreadedLevelLightEngine;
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

public class ConvertedFeatureInputOracle {
    static PalettedContainerFactory factory;
    static final Heightmap.Types[] FINAL = {
        Heightmap.Types.WORLD_SURFACE, Heightmap.Types.OCEAN_FLOOR,
        Heightmap.Types.MOTION_BLOCKING, Heightmap.Types.MOTION_BLOCKING_NO_LEAVES
    };
    static final Heightmap.Types[] WORLDGEN = {
        Heightmap.Types.WORLD_SURFACE_WG, Heightmap.Types.OCEAN_FLOOR_WG
    };
    static class FakeLight extends ThreadedLevelLightEngine {
        FakeLight() { super(null, null, false, null, null); }
        @Override public void checkBlock(BlockPos pos) { }
        @Override public void updateSectionStatus(SectionPos pos, boolean empty) { }
    }
    static class FakeCache extends ServerChunkCache {
        FakeLight light;
        FakeCache() { super(null, null, null, null, null, null, 0, 0, false, null); }
        @Override public ThreadedLevelLightEngine getLightEngine() { return light; }
        @Override public void onSectionEmptinessChanged(int x, int y, int z, boolean empty) { }
    }
    static class TracingSection extends LevelChunkSection {
        final List<String> writes = new ArrayList<>();
        final List<String> states = new ArrayList<>();
        String operation = "";
        TracingSection(PalettedContainerFactory factory) { super(factory); }
        void copyFrom(LevelChunkSection source) {
            for (int y = 0; y < 16; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
                super.setBlockState(x, y, z, source.getBlockState(x, y, z), false);
        }
        @Override public BlockState setBlockState(int x, int y, int z, BlockState state, boolean lock) {
            var previous = super.setBlockState(x, y, z, state, lock);
            if (previous != state) {
                writes.add(x + "," + y + "," + z);
                states.add(operation + ":" + BuiltInRegistries.BLOCK.getKey(previous.getBlock())
                    + ">" + BuiltInRegistries.BLOCK.getKey(state.getBlock()));
            }
            return previous;
        }
    }
    static class TestLevel extends ServerLevel {
        FakeCache cache;
        TestLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
        @Override public PalettedContainerFactory palettedContainerFactory() { return factory; }
        @Override public ServerChunkCache getChunkSource() { return cache; }
    }
    static boolean hasMap(LevelChunk chunk, Heightmap.Types type) {
        for (var entry : chunk.getHeightmaps()) if (entry.getKey() == type) return true;
        return false;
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
        var f = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        f.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) f.get(null);
        var biome = Holder.direct((Biome) unsafe.allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var level = (TestLevel) unsafe.allocateInstance(TestLevel.class);
        level.cache = (FakeCache) unsafe.allocateInstance(FakeCache.class);
        level.cache.light = (FakeLight) unsafe.allocateInstance(FakeLight.class);
        var lines = new ArrayList<String>();
        for (boolean primed : List.of(false, true)) {
            for (String edit : List.of("none", "stone", "water")) {
                var proto = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
                    LevelHeightAccessor.create(0, 16), factory, null);
                proto.setPersistedStatus(ChunkStatus.TERRAIN);
                for (int y = 0; y < 8; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
                    proto.getSection(0).setBlockState(x, y, z, Blocks.STONE.defaultBlockState(), false);
                Heightmap.primeHeightmaps(proto, EnumSet.copyOf(Arrays.asList(FINAL)));
                if (primed) Heightmap.primeHeightmaps(proto, EnumSet.copyOf(Arrays.asList(WORLDGEN)));
                var full = new LevelChunk(level, proto, null);
                boolean absent = !hasMap(full, WORLDGEN[0]) && !hasMap(full, WORLDGEN[1]);
                if (!edit.equals("none")) {
                    var state = (edit.equals("water") ? Blocks.WATER : Blocks.STONE).defaultBlockState();
                    full.getSection(0).setBlockState(0, 10, 0, state, false);
                    for (var entry : full.getHeightmaps()) entry.getValue().update(0, 10, 0, state);
                }
                int surface = full.getHeight(WORLDGEN[0], 0, 0) + 1;
                int ocean = full.getHeight(WORLDGEN[1], 0, 0) + 1;
                lines.add(primed + " " + edit + " " + absent + " " + surface + " " + ocean
                    + " " + (full.getHeight(FINAL[0], 0, 0) + 1)
                    + " " + (full.getHeight(FINAL[1], 0, 0) + 1)
                    + " " + (full.getHeight(FINAL[2], 0, 0) + 1)
                    + " " + (full.getHeight(FINAL[3], 0, 0) + 1));
            }
        }
        for (boolean primed : List.of(false, true)) {
            var proto = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
                LevelHeightAccessor.create(0, 16), factory, null);
            proto.setPersistedStatus(ChunkStatus.TERRAIN);
            for (int y = 0; y < 8; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
                proto.getSection(0).setBlockState(x, y, z, Blocks.STONE.defaultBlockState(), false);
            Heightmap.primeHeightmaps(proto, EnumSet.copyOf(Arrays.asList(FINAL)));
            if (primed) Heightmap.primeHeightmaps(proto, EnumSet.copyOf(Arrays.asList(WORLDGEN)));
            var full = new LevelChunk(level, proto, null);
            int surface = full.getHeight(WORLDGEN[0], 0, 0) + 1;
            boolean oceanAbsent = !hasMap(full, WORLDGEN[1]);
            full.getSection(0).setBlockState(0, 12, 0, Blocks.STONE.defaultBlockState(), false);
            int ocean = full.getHeight(WORLDGEN[1], 0, 0) + 1;
            lines.add(primed + " ordered " + oceanAbsent + " " + surface + " " + ocean);
        }
        for (String scenario : List.of("direct", "one_map", "direct_then_set", "set", "primed", "same")) {
            var proto = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
                LevelHeightAccessor.create(0, 16), factory, null);
            proto.setPersistedStatus(ChunkStatus.TERRAIN);
            for (int y = 0; y < 8; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
                proto.getSection(0).setBlockState(x, y, z, Blocks.STONE.defaultBlockState(), false);
            Heightmap.primeHeightmaps(proto, EnumSet.copyOf(Arrays.asList(FINAL)));
            var full = new LevelChunk(level, proto, null);
            if (scenario.equals("one_map") || scenario.equals("primed"))
                full.getHeight(WORLDGEN[0], 0, 0);
            if (scenario.equals("primed")) full.getHeight(WORLDGEN[1], 0, 0);
            if (scenario.equals("direct") || scenario.equals("one_map") || scenario.equals("direct_then_set"))
                full.getSection(0).setBlockState(0, 12, 0, Blocks.STONE.defaultBlockState(), false);
            if (scenario.equals("direct_then_set"))
                full.setBlockState(new BlockPos(0, 7, 0), Blocks.ANCIENT_DEBRIS.defaultBlockState(), 2);
            if (scenario.equals("same"))
                full.getSection(0).setBlockState(0, 12, 0, Blocks.ANCIENT_DEBRIS.defaultBlockState(), false);
            if (scenario.equals("set") || scenario.equals("primed") || scenario.equals("same"))
                full.setBlockState(new BlockPos(0, 12, 0), Blocks.ANCIENT_DEBRIS.defaultBlockState(), 2);
            boolean absentSurface = !hasMap(full, WORLDGEN[0]);
            boolean absentOcean = !hasMap(full, WORLDGEN[1]);
            int surface = full.getHeight(WORLDGEN[0], 0, 0) + 1;
            int ocean = full.getHeight(WORLDGEN[1], 0, 0) + 1;
            lines.add("write " + scenario + " " + absentSurface + " " + absentOcean + " " + surface + " " + ocean
                + " " + (full.getHeight(FINAL[0], 0, 0) + 1)
                + " " + (full.getHeight(FINAL[1], 0, 0) + 1)
                + " " + (full.getHeight(FINAL[2], 0, 0) + 1)
                + " " + (full.getHeight(FINAL[3], 0, 0) + 1));
        }
        var entityProto = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        entityProto.setPersistedStatus(ChunkStatus.TERRAIN);
        Heightmap.primeHeightmaps(entityProto, EnumSet.copyOf(Arrays.asList(FINAL)));
        var entityFull = new LevelChunk(level, entityProto, null);
        entityFull.addEntity((net.minecraft.world.entity.Entity) null);
        lines.add("entity full " + entityProto.getEntities().isEmpty());
        var oreProto = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        oreProto.setPersistedStatus(ChunkStatus.TERRAIN);
        for (int y = 0; y < 8; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
            oreProto.getSection(0).setBlockState(x, y, z, Blocks.STONE.defaultBlockState(), false);
        Heightmap.primeHeightmaps(oreProto, EnumSet.copyOf(Arrays.asList(FINAL)));
        var oreFull = new LevelChunk(level, oreProto, null);
        var traceSection = new TracingSection(factory);
        traceSection.copyFrom(oreFull.getSection(0));
        oreFull.getSections()[0] = traceSection;
        var generationLevel = (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
            new Class[] { WorldGenLevel.class }, (object, method, values) -> switch (method.getName()) {
                case "getHeight" -> values == null || values.length == 0 ? 16
                    : oreFull.getHeight((Heightmap.Types) values[0], (int) values[1], (int) values[2]) + 1;
                case "getMinY" -> 0;
                case "getSectionsCount" -> 1;
                case "getSectionIndex" -> Math.floorDiv((int) values[0], 16);
                case "isOutsideBuildHeight" -> (int) values[0] < 0 || (int) values[0] >= 16;
                case "ensureCanWrite" -> {
                    var pos = (BlockPos) values[0];
                    yield pos.getX() >= 0 && pos.getX() < 16 && pos.getZ() >= 0 && pos.getZ() < 16;
                }
                case "getChunk" -> {
                    if ((int) values[0] != 0 || (int) values[1] != 0)
                        throw new AssertionError("unexpected ore neighbor");
                    yield oreFull;
                }
                default -> throw new UnsupportedOperationException(method.getName());
            });
        var oreRandom = new WorldgenRandom(new XoroshiroRandomSource(123));
        var oreTargets = List.of(new BlockReplacement(new BlockMatchTest(Blocks.STONE),
            Blocks.DIAMOND_ORE.defaultBlockState()));
        boolean orePlaced = new OreFeature(oreTargets, 33, 0.0f)
            .place(generationLevel, null, oreRandom, new BlockPos(8, 4, 8));
        var orePositions = new ArrayList<String>();
        for (int x = 0; x < 16; x++) for (int y = 0; y < 8; y++) for (int z = 0; z < 16; z++)
            if (oreFull.getBlockState(new BlockPos(x, y, z)).is(Blocks.DIAMOND_ORE))
                orePositions.add(x + "," + y + "," + z);
        lines.add("ore " + orePlaced + " " + oreRandom.nextLong() + " "
            + hasMap(oreFull, WORLDGEN[1]) + " " + hasMap(oreFull, WORLDGEN[0]) + " "
            + String.join(";", orePositions));
        lines.add("ore_order " + String.join(";", traceSection.writes));
        var historyProto = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        historyProto.setPersistedStatus(ChunkStatus.TERRAIN);
        for (int y = 0; y < 8; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
            historyProto.getSection(0).setBlockState(x, y, z, Blocks.STONE.defaultBlockState(), false);
        Heightmap.primeHeightmaps(historyProto, EnumSet.copyOf(Arrays.asList(FINAL)));
        var historyFull = new LevelChunk(level, historyProto, null);
        var historySection = new TracingSection(factory);
        historySection.copyFrom(historyFull.getSection(0));
        historyFull.getSections()[0] = historySection;
        var historyPos = new BlockPos(0, 10, 0);
        historySection.operation = "postprocessing";
        historyFull.setBlockState(historyPos, Blocks.STONE.defaultBlockState(), 2);
        historySection.operation = "direct";
        historySection.setBlockState(0, 10, 0, Blocks.AIR.defaultBlockState(), false);
        historySection.operation = "chunk";
        historyFull.setBlockState(historyPos, Blocks.ANCIENT_DEBRIS.defaultBlockState(), 2);
        lines.add("history " + String.join(";", historySection.states));
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
