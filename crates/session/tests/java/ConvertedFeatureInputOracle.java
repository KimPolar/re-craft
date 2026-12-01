import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.Heightmap;

public class ConvertedFeatureInputOracle {
    static PalettedContainerFactory factory;
    static final Heightmap.Types[] FINAL = {
        Heightmap.Types.WORLD_SURFACE, Heightmap.Types.OCEAN_FLOOR,
        Heightmap.Types.MOTION_BLOCKING, Heightmap.Types.MOTION_BLOCKING_NO_LEAVES
    };
    static final Heightmap.Types[] WORLDGEN = {
        Heightmap.Types.WORLD_SURFACE_WG, Heightmap.Types.OCEAN_FLOOR_WG
    };
    static class TestLevel extends ServerLevel {
        TestLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
        @Override public PalettedContainerFactory palettedContainerFactory() { return factory; }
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
        var f = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        f.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) f.get(null);
        var biome = Holder.direct((Biome) unsafe.allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var level = (TestLevel) unsafe.allocateInstance(TestLevel.class);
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
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
