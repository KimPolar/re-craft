import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.Heightmap;

public class CreatureHeightmapPrimingOracle {
    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        bind.invoke(Blocks.STONE.builtInRegistryHolder(), List.of(
            BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP, BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP_NO_LEAVES));
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var biome = Holder.direct((Biome) unsafe.allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>(); ids.add(biome);
        var factory = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var types = new Heightmap.Types[] { Heightmap.Types.WORLD_SURFACE, Heightmap.Types.OCEAN_FLOOR,
            Heightmap.Types.MOTION_BLOCKING, Heightmap.Types.MOTION_BLOCKING_NO_LEAVES };
        var lines = new ArrayList<String>();
        for (var type : types) {
            var chunk = new ProtoChunk(new ChunkPos(-1, 0), UpgradeData.EMPTY,
                LevelHeightAccessor.create(-16, 32), factory, null);
            chunk.setPersistedStatus(ChunkStatus.TERRAIN);
            chunk.getSection(0).setBlockState(0, 15, 0, Blocks.STONE.defaultBlockState(), false);
            chunk.getSection(0).setBlockState(1, 7, 0, Blocks.WATER.defaultBlockState(), false);
            chunk.getHeight(type, 0, 0);
            var heights = chunk.getOrCreateHeightmapUnprimed(type);
            var line = new StringBuilder(type.getSerializationKey());
            for (int z = 0; z < 16; z++)
                for (int x = 0; x < 16; x++) line.append(' ').append(heights.getFirstAvailable(x, z));
            lines.add(line.toString());
        }
        out.println("BEGIN_RESULT");
        lines.forEach(out::println);
        out.println("END_RESULT");
    }
}
