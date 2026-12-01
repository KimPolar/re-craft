import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.*;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.WorldGenRegion;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.*;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;

/** Inspect the actual FULL chunk's fastutil postprocessing lists. */
public class ConvertedFeatureMarkOracle {
    static PalettedContainerFactory factory;
    static class FakeLevel extends ServerLevel {
        FakeLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 32; }
        @Override public PalettedContainerFactory palettedContainerFactory() { return factory; }
    }
    static class FakeRegion extends WorldGenRegion {
        ChunkAccess chunk;
        FakeRegion() { super(null, null, null, null); }
        @Override public ChunkAccess getChunk(int x, int z) { return chunk; }
        @Override public ChunkAccess getChunk(int x, int z, ChunkStatus status, boolean create) {
            return chunk;
        }
    }
    static String xs(List<Short> values, int section, ChunkPos chunk) {
        return String.join(",", values.stream()
            .map(value -> Integer.toString(ProtoChunk.unpackOffsetCoordinates(value, section, chunk).getX()))
            .toList());
    }
    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var lookup = VanillaRegistries.createWorldLookup();
        var biome = lookup.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) unsafeField.get(null);
        var level = (FakeLevel) unsafe.allocateInstance(FakeLevel.class);
        var pos = new ChunkPos(0, 0);
        var proto = new ProtoChunk(pos, UpgradeData.EMPTY, LevelHeightAccessor.create(0, 32), factory, null);
        var region = (FakeRegion) unsafe.allocateInstance(FakeRegion.class);
        var mark = WorldGenRegion.class.getDeclaredMethod("markPosForPostProcessing", BlockPos.class);
        mark.setAccessible(true);
        region.chunk = proto;
        for (var block : List.of(new BlockPos(1, 8, 1), new BlockPos(2, 8, 1),
                new BlockPos(4, 8, 1), new BlockPos(4, 8, 1),
                new BlockPos(3, 24, 1), new BlockPos(5, 24, 1)))
            mark.invoke(region, block);
        var proto0 = new ArrayList<Short>();
        var proto1 = new ArrayList<Short>();
        for (short value : proto.getPostProcessing()[0]) proto0.add(value);
        for (short value : proto.getPostProcessing()[1]) proto1.add(value);
        var full = new LevelChunk(level, proto, null);
        region.chunk = full;
        var sections = full.getPostProcessing();
        for (var block : List.of(new BlockPos(6, 8, 1), new BlockPos(6, 8, 1), new BlockPos(7, 24, 1)))
            mark.invoke(region, block);
        var full0 = new ArrayList<Short>();
        var full1 = new ArrayList<Short>();
        for (short value : sections[0]) full0.add(value);
        for (short value : sections[1]) full1.add(value);
        sections[0].clear();
        mark.invoke(region, new BlockPos(8, 8, 1));
        out.println("BEGIN_RESULT");
        out.println("proto0 " + xs(proto0, 0, pos));
        out.println("proto1 " + xs(proto1, 1, pos));
        out.println("full0 " + xs(full0, 0, pos));
        out.println("full1 " + xs(full1, 1, pos));
        out.println("after_clear " + sections[0].size());
        out.println("END_RESULT");
    }
}
