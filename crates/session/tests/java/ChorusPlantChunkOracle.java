import java.lang.reflect.Field;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.WorldGenRegion;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.feature.ChorusPlantFeature;

public class ChorusPlantChunkOracle {
    static class FakeLevel extends ServerLevel {
        FakeLevel() { super(null,null,null,null,null,null,false,0L,List.of(),false); }
        @Override public RegistryAccess registryAccess() { return RegistryAccess.EMPTY; }
        @Override public void updatePOIOnBlockStateChange(BlockPos pos, BlockState before, BlockState after) {}
    }
    static class FakeRegion extends WorldGenRegion {
        Map<ChunkPos,ProtoChunk> chunks;
        boolean restricted;
        FakeRegion() { super(null,null,null,null); }
        @Override public boolean ensureCanWrite(BlockPos pos) {
            return !restricted || ((pos.getX()>>4)==0 && (pos.getZ()>>4)==0);
        }
        @Override public ChunkAccess getChunk(int x,int z) {
            var result=chunks.get(new ChunkPos(x,z));
            if(result==null)throw new IllegalStateException("missing chunk " + x + "," + z);
            return result;
        }
        @Override public ChunkAccess getChunk(int x,int z,ChunkStatus status,boolean create) { return getChunk(x,z); }
        @Override public BlockState getBlockState(BlockPos pos) { return getChunk(pos.getX()>>4,pos.getZ()>>4).getBlockState(pos); }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 64; }
    }
    static String key(BlockState state) {
        var properties=new TreeMap<String,String>();
        state.getValues().forEach(e -> properties.put(e.property().getName(),e.valueName()));
        var text=new StringBuilder(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()).append('|');
        properties.forEach((name,value) -> text.append(name).append('=').append(value).append(';'));
        return text.toString();
    }
    public static void main(String[] args) throws Exception {
        var out=System.out;SharedConstants.tryDetectVersion();Bootstrap.bootStrap();
        var bind=Holder.Reference.class.getDeclaredMethod("bindTags",Collection.class);bind.setAccessible(true);
        bind.invoke(Blocks.END_STONE.builtInRegistryHolder(),List.of(BlockTags.SUPPORTS_CHORUS_PLANT,
            BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP,BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP_NO_LEAVES));
        var field=sun.misc.Unsafe.class.getDeclaredField("theUnsafe");field.setAccessible(true);
        var unsafe=(sun.misc.Unsafe)field.get(null);
        var server=(FakeLevel)unsafe.allocateInstance(FakeLevel.class);
        var biome=Holder.direct((Biome)unsafe.allocateInstance(Biome.class));
        var ids=new IdMapper<Holder<Biome>>();ids.add(biome);
        var palette=new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(),null,Strategy.createForBiomes(ids),biome,null);
        int index=0;
        for(int originX:new int[]{8,15})for(boolean restricted:new boolean[]{false,true})
            for(long seed:new long[]{-1,0,42}) {
                var chunks=new HashMap<ChunkPos,ProtoChunk>();
                for(int cz=-1;cz<=1;cz++)for(int cx=-1;cx<=1;cx++) {
                    var chunk=new ProtoChunk(new ChunkPos(cx,cz),UpgradeData.EMPTY,LevelHeightAccessor.create(0,64),palette,null);
                    chunk.setPersistedStatus(ChunkStatus.TERRAIN);
                    for(int y=0;y<8;y++)for(int z=0;z<16;z++)for(int x=0;x<16;x++)
                        chunk.getSection(0).setBlockState(x,y,z,Blocks.END_STONE.defaultBlockState(),false);
                    Heightmap.primeHeightmaps(chunk,EnumSet.of(Heightmap.Types.WORLD_SURFACE,
                        Heightmap.Types.OCEAN_FLOOR,Heightmap.Types.MOTION_BLOCKING,Heightmap.Types.MOTION_BLOCKING_NO_LEAVES));
                    chunks.put(new ChunkPos(cx,cz),chunk);
                }
                var region=(FakeRegion)unsafe.allocateInstance(FakeRegion.class);
                region.chunks=chunks;region.restricted=restricted;
                Field levelField=WorldGenRegion.class.getDeclaredField("level");
                unsafe.putObject(region,unsafe.objectFieldOffset(levelField),server);
                var random=new WorldgenRandom(new XoroshiroRandomSource(seed));
                boolean placed=new ChorusPlantFeature().place(region,null,random,new BlockPos(originX,8,8));
                int marks=0;for(var chunk:chunks.values())for(var list:chunk.getPostProcessing())if(list!=null)marks+=list.size();
                out.printf("C %d %d %s %d %s %d %d%n",index++,originX,restricted,seed,placed,random.nextLong(),marks);
                for(int z=0;z<=16;z++)for(int x=originX-8;x<=originX+8;x++) {
                    var chunk=chunks.get(new ChunkPos(x>>4,z>>4));
                    for(int y=0;y<32;y++)out.printf("B %d %d %d %s%n",x,y,z,key(chunk.getBlockState(new BlockPos(x,y,z))));
                    out.printf("H %d %d %d %d %d %d%n",x,z,
                        chunk.getHeight(Heightmap.Types.WORLD_SURFACE,x,z)+1,
                        chunk.getHeight(Heightmap.Types.OCEAN_FLOOR,x,z)+1,
                        chunk.getHeight(Heightmap.Types.MOTION_BLOCKING,x,z)+1,
                        chunk.getHeight(Heightmap.Types.MOTION_BLOCKING_NO_LEAVES,x,z)+1);
                }
            }
    }
}
