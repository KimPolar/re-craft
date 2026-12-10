import java.lang.reflect.Field;
import java.nio.file.Path;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtIo;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.WorldGenRegion;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.entity.TheEndGatewayBlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.WorldgenRandom;
import net.minecraft.world.level.levelgen.XoroshiroRandomSource;
import net.minecraft.world.level.levelgen.feature.EndGatewayFeature;

public class EndGatewayRegionOracle {
    static class FakeLevel extends ServerLevel {
        FakeLevel() { super(null,null,null,null,null,null,false,0L,List.of(),false); }
        @Override public RegistryAccess registryAccess() { return RegistryAccess.EMPTY; }
        @Override public void updatePOIOnBlockStateChange(BlockPos pos, BlockState before, BlockState after) {}
    }
    static class FakeRegion extends WorldGenRegion {
        ProtoChunk chunk;
        boolean rejectCenter;
        FakeRegion() { super(null,null,null,null); }
        @Override public boolean ensureCanWrite(BlockPos pos) { return !rejectCenter || !pos.equals(new BlockPos(8,8,8)); }
        @Override public ChunkAccess getChunk(int x,int z) { return chunk; }
        @Override public ChunkAccess getChunk(int x,int z,ChunkStatus status,boolean create) { return chunk; }
        @Override public int getMinY() { return 0; }
        @Override public int getHeight() { return 16; }
    }
    static String name(BlockState state) { return BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString(); }
    public static void main(String[] args) throws Exception {
        var out=System.out; SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var field=sun.misc.Unsafe.class.getDeclaredField("theUnsafe");field.setAccessible(true);
        var unsafe=(sun.misc.Unsafe)field.get(null);
        var level=(FakeLevel)unsafe.allocateInstance(FakeLevel.class);
        var biome=Holder.direct((Biome)unsafe.allocateInstance(Biome.class));
        var ids=new IdMapper<Holder<Biome>>();ids.add(biome);
        var palette=new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(),null,Strategy.createForBiomes(ids),biome,null);
        int index=0;
        for(int mode=0;mode<6;mode++)for(boolean exit:new boolean[]{false,true})for(boolean exact:new boolean[]{false,true}) {
            var pos=new BlockPos(8,8,8);
            var overwritten=new BlockPos(7,6,7);
            var chunk=new ProtoChunk(new ChunkPos(0,0),UpgradeData.EMPTY,LevelHeightAccessor.create(0,16),palette,null);
            chunk.setPersistedStatus(ChunkStatus.TERRAIN);
            if(mode>=2) {
                var existing=mode>=4?overwritten:pos;
                chunk.setBlockState(existing,Blocks.END_GATEWAY.defaultBlockState(),3);
                if(mode==2||mode==4) {
                    var dummy=new CompoundTag();dummy.putString("id","DUMMY");
                    dummy.putInt("x",existing.getX());dummy.putInt("y",existing.getY());dummy.putInt("z",existing.getZ());
                    chunk.setBlockEntityNbt(dummy);
                } else chunk.setBlockEntity(new TheEndGatewayBlockEntity(existing,Blocks.END_GATEWAY.defaultBlockState()));
            }
            var region=(FakeRegion)unsafe.allocateInstance(FakeRegion.class);
            region.chunk=chunk;region.rejectCenter=mode==1||mode==2;
            Field levelField=WorldGenRegion.class.getDeclaredField("level");
            unsafe.putObject(region,unsafe.objectFieldOffset(levelField),level);
            var random=new WorldgenRandom(new XoroshiroRandomSource(42));
            var feature=new EndGatewayFeature(exit?Optional.of(new BlockPos(100,50,0)):Optional.empty(),exact);
            boolean placed=feature.place(region,null,random,pos);
            var pending=chunk.getBlockEntityNbt(pos);
            var live=chunk.getBlockEntity(pos);
            var saved=chunk.getBlockEntityNbtForSaving(pos,RegistryAccess.EMPTY);
            if(args.length>0&&saved!=null)NbtIo.write(saved,Path.of(args[0]).resolve(index+".nbt"));
            int marks=0;for(var section:chunk.getPostProcessing())if(section!=null)marks+=section.size();
            boolean stale=chunk.getBlockEntityNbt(overwritten)!=null||chunk.getBlockEntity(overwritten)!=null;
            out.printf("C %d %d %s %s %s %d %s %s %s %d %s%n",index,mode,exit,exact,placed,
                random.nextLong(),pending!=null,live!=null,saved!=null,marks,stale);
            for(int z=7;z<=9;z++)for(int y=6;y<=10;y++)for(int x=7;x<=9;x++)
                out.printf("B %d %d %d %s%n",x,y,z,name(chunk.getBlockState(new BlockPos(x,y,z))));
            index++;
        }
    }
}
