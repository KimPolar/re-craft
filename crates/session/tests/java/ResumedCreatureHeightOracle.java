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

public class ResumedCreatureHeightOracle {
    static PalettedContainerFactory factory;
    static final Heightmap.Types[] TYPES = {
        Heightmap.Types.WORLD_SURFACE, Heightmap.Types.OCEAN_FLOOR,
        Heightmap.Types.MOTION_BLOCKING, Heightmap.Types.MOTION_BLOCKING_NO_LEAVES
    };
    static class TestLevel extends ServerLevel {
        TestLevel() { super(null, null, null, null, null, null, false, 0L, List.of(), false); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
        @Override public PalettedContainerFactory palettedContainerFactory() { return factory; }
    }
    static ProtoChunk source(boolean primed) {
        var chunk = new ProtoChunk(new ChunkPos(0, 0), UpgradeData.EMPTY,
            LevelHeightAccessor.create(0, 16), factory, null);
        chunk.setPersistedStatus(ChunkStatus.TERRAIN);
        for (int y = 0; y < 8; y++)
            chunk.getSection(0).setBlockState(0, y, 0, Blocks.STONE.defaultBlockState(), false);
        if (primed) Heightmap.primeHeightmaps(chunk, EnumSet.copyOf(Arrays.asList(TYPES)));
        return chunk;
    }
    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        for (var block : List.of(Blocks.STONE, Blocks.DIRT))
            bind.invoke(block.builtInRegistryHolder(), List.of(BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP,
                BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP_NO_LEAVES));
        var f = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        f.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) f.get(null);
        var biome = Holder.direct((Biome) unsafe.allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>(); ids.add(biome);
        factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var level = (TestLevel) unsafe.allocateInstance(TestLevel.class);
        var lines = new ArrayList<String>();
        for (boolean primed : List.of(false, true)) {
            for (String edit : List.of("none", "same", "raised", "liquid")) {
                var proto = source(primed);
                var reference = source(primed);
                var full = new LevelChunk(level, proto, null);
                if (!edit.equals("none")) {
                    int y = edit.equals("same") ? 7 : 10;
                    var state = (edit.equals("same") ? Blocks.DIRT
                        : edit.equals("liquid") ? Blocks.WATER : Blocks.STONE).defaultBlockState();
                    full.getSection(0).setBlockState(0, y, 0, state, false);
                    for (var entry : full.getHeightmaps()) entry.getValue().update(0, y, 0, state);
                }
                for (var type : TYPES) {
                    int original = reference.getHeight(type, 0, 0) + 1;
                    int actual = full.getHeight(type, 0, 0) + 1;
                    lines.add(primed + " " + edit + " " + type.getSerializationKey()
                        + " " + original + " " + actual);
                }
            }
        }
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
