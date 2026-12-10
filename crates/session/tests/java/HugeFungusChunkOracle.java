import java.lang.reflect.*;
import java.util.*;
import java.util.function.Predicate;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.dimension.LevelStem;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.blockpredicates.BlockPredicate;
import net.minecraft.world.level.levelgen.feature.HugeFungusFeature;
import net.minecraft.world.level.levelgen.presets.WorldPresets;

public class HugeFungusChunkOracle {
    static String key(BlockState state) {
        var props = new TreeMap<String,String>();
        state.getValues().forEach(e -> props.put(e.property().getName(), e.valueName()));
        var result = new StringBuilder(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()).append('|');
        props.forEach((name,value) -> result.append(name).append('=').append(value).append(';'));
        return result.toString();
    }
    public static void main(String[] args) throws Exception {
        var out = System.out;
        SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var generator = WorldPresets.createNormalWorldDimensions(VanillaRegistries.createWorldLookup())
            .get(LevelStem.NETHER).orElseThrow().generator();
        var bind = Holder.Reference.class.getDeclaredMethod("bindTags", Collection.class);
        bind.setAccessible(true);
        for (var block : List.of(Blocks.STONE, Blocks.CRIMSON_NYLIUM, Blocks.CRIMSON_STEM,
                Blocks.NETHER_WART_BLOCK, Blocks.SHROOMLIGHT))
            bind.invoke(block.builtInRegistryHolder(), List.of(BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP,
                BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP_NO_LEAVES));
        var unsafeField = sun.misc.Unsafe.class.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        var unsafe = (sun.misc.Unsafe)unsafeField.get(null);
        var biome = Holder.direct((Biome)unsafe.allocateInstance(Biome.class));
        var ids = new IdMapper<Holder<Biome>>(); ids.add(biome);
        var palette = new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(), null, Strategy.createForBiomes(ids), biome, null);
        var height = LevelHeightAccessor.create(0, 16);
        for (boolean planted : new boolean[]{false,true})
        for (boolean restricted : new boolean[]{false,true}) for (long seed : new long[]{0,8,10,12,42}) {
            var chunks = new HashMap<ChunkPos,ProtoChunk>();
            for (int cx=-1; cx<=1; cx++) for (int cz=-1; cz<=1; cz++) {
                var chunk = new ProtoChunk(new ChunkPos(cx,cz), UpgradeData.EMPTY, height, palette, null);
                chunk.setPersistedStatus(ChunkStatus.TERRAIN);
                for (int y=0;y<8;y++) for (int z=0;z<16;z++) for (int x=0;x<16;x++)
                    chunk.getSection(0).setBlockState(x,y,z,Blocks.STONE.defaultBlockState(),false);
                chunks.put(new ChunkPos(cx,cz),chunk);
            }
            var origin = new BlockPos(15,8,8);
            chunks.get(new ChunkPos(0,0)).getSection(0).setBlockState(15,7,8,Blocks.CRIMSON_NYLIUM.defaultBlockState(),false);
            if(planted) chunks.get(new ChunkPos(0,0)).getSection(0).setBlockState(15,9,8,Blocks.CRIMSON_ROOTS.defaultBlockState(),false);
            for (var chunk : chunks.values()) Heightmap.primeHeightmaps(chunk, EnumSet.of(
                Heightmap.Types.WORLD_SURFACE_WG, Heightmap.Types.OCEAN_FLOOR_WG,
                Heightmap.Types.WORLD_SURFACE, Heightmap.Types.OCEAN_FLOOR,
                Heightmap.Types.MOTION_BLOCKING, Heightmap.Types.MOTION_BLOCKING_NO_LEAVES));
            int[] destroyed={0};
            var world = (WorldGenLevel)Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
                new Class[]{WorldGenLevel.class}, (object,method,a) -> {
                    var pos=(BlockPos)a[0];
                    var cp=new ChunkPos(pos.getX() >> 4,pos.getZ() >> 4);
                    var chunk=chunks.get(cp);
                    if(chunk==null)throw new AssertionError("missing chunk " + cp);
                    var old=(pos.getY()<0 || pos.getY()>=16)?Blocks.VOID_AIR.defaultBlockState():chunk.getBlockState(pos);
                    return switch(method.getName()) {
                        case "getBlockState" -> old;
                        case "isEmptyBlock" -> old.isAir();
                        case "isStateAtPosition" -> ((Predicate<BlockState>)a[1]).test(old);
                        case "destroyBlock" -> {
                            if(old.isAir())yield false;
                            destroyed[0]++;
                            if(pos.getY()<0 || pos.getY()>=16 || (restricted && !cp.equals(new ChunkPos(0,0))))yield false;
                            chunk.setBlockState(pos,Blocks.AIR.defaultBlockState(),3);
                            yield true;
                        }
                        case "setBlock", "setBlockAndUpdate" -> {
                            if(pos.getY()<0 || pos.getY()>=16 || (restricted && !cp.equals(new ChunkPos(0,0)))) yield false;
                            int flags=method.getName().equals("setBlockAndUpdate")?3:(int)a[2];
                            chunk.setBlockState(pos,(BlockState)a[1],flags);
                            yield true;
                        }
                        default -> throw new UnsupportedOperationException(method.toString());
                    };
                });
            var feature = new HugeFungusFeature(Blocks.CRIMSON_NYLIUM.defaultBlockState(),
                Blocks.CRIMSON_STEM.defaultBlockState(),Blocks.NETHER_WART_BLOCK.defaultBlockState(),
                Blocks.SHROOMLIGHT.defaultBlockState(), BlockPredicate.matchesBlocks(Blocks.STONE),planted);
            var random = new WorldgenRandom(new XoroshiroRandomSource(seed));
            boolean placed=feature.place(world,generator,random,origin);
            out.printf("C %s %s %d %s %d %d%n",planted,restricted,seed,placed,random.nextLong(),destroyed[0]);
            for(int x=8;x<=22;x++)for(int z=1;z<=15;z++)for(int y=8;y<16;y++) {
                var state=chunks.get(new ChunkPos(x>>4,z>>4)).getBlockState(new BlockPos(x,y,z));
                if(!state.isAir()) out.printf("B %d %d %d %s%n",x,y,z,key(state));
            }
            for(int x=8;x<=22;x++)for(int z=1;z<=15;z++) {
                var chunk=chunks.get(new ChunkPos(x>>4,z>>4));
                out.printf("H %d %d %d %d %d %d%n",x,z,
                    chunk.getHeight(Heightmap.Types.WORLD_SURFACE,x,z)+1,
                    chunk.getHeight(Heightmap.Types.OCEAN_FLOOR,x,z)+1,
                    chunk.getHeight(Heightmap.Types.MOTION_BLOCKING,x,z)+1,
                    chunk.getHeight(Heightmap.Types.MOTION_BLOCKING_NO_LEAVES,x,z)+1);
            }
        }
    }
}
