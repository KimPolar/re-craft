import java.lang.reflect.Proxy;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.server.Bootstrap;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.feature.EndPlatformFeature;

public class EndPlatformChunkOracle {
    static String name(BlockState state) {
        return net.minecraft.core.registries.BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString();
    }

    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        for (var block : List.of(Blocks.STONE, Blocks.END_STONE, Blocks.OBSIDIAN))
            bind.invoke(block.builtInRegistryHolder(), List.of(BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP,
                BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP_NO_LEAVES));
        var field = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        var unsafe = (sun.misc.Unsafe) field.get(null);
        var biome = Holder.direct((Biome) unsafe.allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>();
        ids.add(biome);
        var palette = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var height = LevelHeightAccessor.create(0, 16);
        for (int originY : new int[]{0, 8, 15, 16}) for (boolean restricted : new boolean[]{false, true}) {
            var chunks = new HashMap<ChunkPos, ProtoChunk>();
            for (int cx = 0; cx <= 1; cx++) {
                var chunk = new ProtoChunk(new ChunkPos(cx, 0), UpgradeData.EMPTY, height, palette, null);
                chunk.setPersistedStatus(ChunkStatus.TERRAIN);
                for (int y = 0; y < 8; y++) for (int z = 0; z < 16; z++) for (int x = 0; x < 16; x++)
                    chunk.getSection(0).setBlockState(x, y, z, Blocks.STONE.defaultBlockState(), false);
                chunks.put(new ChunkPos(cx, 0), chunk);
            }
            chunks.get(new ChunkPos(0, 0)).getSection(0)
                .setBlockState(15, 10, 8, Blocks.END_STONE.defaultBlockState(), false);
            for (var chunk : chunks.values()) Heightmap.primeHeightmaps(chunk, EnumSet.of(
                Heightmap.Types.WORLD_SURFACE, Heightmap.Types.OCEAN_FLOOR,
                Heightmap.Types.MOTION_BLOCKING, Heightmap.Types.MOTION_BLOCKING_NO_LEAVES));
            var world = (WorldGenLevel) Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
                new Class[]{WorldGenLevel.class}, (object, method, arguments) -> {
                    var pos = (BlockPos) arguments[0];
                    var cp = new ChunkPos(pos.getX() >> 4, pos.getZ() >> 4);
                    var chunk = chunks.get(cp);
                    if (chunk == null) throw new AssertionError("missing chunk " + cp);
                    return switch (method.getName()) {
                        case "getBlockState" -> chunk.getBlockState(pos);
                        case "setBlockAndUpdate" -> {
                            if (pos.getY() < 0 || pos.getY() >= 16 || (restricted && cp.x() != 0)) yield false;
                            chunk.setBlockState(pos, (BlockState) arguments[1], 3);
                            yield true;
                        }
                        default -> throw new UnsupportedOperationException(method.toString());
                    };
                });
            var random = new WorldgenRandom(new XoroshiroRandomSource(42));
            boolean placed = new EndPlatformFeature().place(world, null, random, new BlockPos(15, originY, 8));
            out.printf("C %d %s %s %d%n", originY, restricted, placed, random.nextLong());
            for (int z = 6; z <= 10; z++) for (int x = 13; x <= 17; x++) {
                var chunk = chunks.get(new ChunkPos(x >> 4, 0));
                for (int y = 0; y < 16; y++)
                    out.printf("B %d %d %d %s%n", x, y, z, name(chunk.getBlockState(new BlockPos(x,y,z))));
                out.printf("H %d %d %d %d %d %d%n", x, z,
                    chunk.getHeight(Heightmap.Types.WORLD_SURFACE,x,z) + 1,
                    chunk.getHeight(Heightmap.Types.OCEAN_FLOOR,x,z) + 1,
                    chunk.getHeight(Heightmap.Types.MOTION_BLOCKING,x,z) + 1,
                    chunk.getHeight(Heightmap.Types.MOTION_BLOCKING_NO_LEAVES,x,z) + 1);
            }
        }
    }
}
