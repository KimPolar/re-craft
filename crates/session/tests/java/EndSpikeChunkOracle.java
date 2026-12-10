import java.lang.reflect.Proxy;
import java.nio.file.Path;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.NbtIo;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.entity.boss.enderdragon.EndCrystal;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.flag.FeatureFlagSet;
import net.minecraft.world.level.*;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.feature.EndSpikeFeature;

public class EndSpikeChunkOracle {
    static class FakeLevel extends ServerLevel {
        boolean enabled;
        FakeLevel() { super(null,null,null,null,null,null,false,0L,List.of(),false); }
        @Override public FeatureFlagSet enabledFeatures() { return enabled ? FeatureFlags.VANILLA_SET : FeatureFlagSet.of(); }
        @Override public int getNextEntityId() { return 1; }
        @Override public RegistryAccess registryAccess() { return RegistryAccess.EMPTY; }
    }
    static String key(BlockState state) {
        var properties = new TreeMap<String,String>();
        state.getValues().forEach(e -> properties.put(e.property().getName(),e.valueName()));
        var result = new StringBuilder(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()).append('|');
        properties.forEach((name,value) -> result.append(name).append('=').append(value).append(';'));
        return result.toString();
    }
    public static void main(String[] args) throws Exception {
        var out=System.out; SharedConstants.tryDetectVersion(); Bootstrap.bootStrap();
        var bind=Holder.Reference.class.getDeclaredMethod("bindTags",Collection.class);bind.setAccessible(true);
        var motion=List.of(BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP,BlockTags.BLOCKS_MOTION_IN_HEIGHTMAP_NO_LEAVES);
        for(var block:List.of(Blocks.STONE,Blocks.END_STONE,Blocks.OBSIDIAN))
            bind.invoke(block.builtInRegistryHolder(),motion);
        var field=sun.misc.Unsafe.class.getDeclaredField("theUnsafe");field.setAccessible(true);
        var unsafe=(sun.misc.Unsafe)field.get(null);
        var server=(FakeLevel)unsafe.allocateInstance(FakeLevel.class);
        var biome=Holder.direct((Biome)unsafe.allocateInstance(Biome.class));
        var ids=new IdMapper<Holder<Biome>>();ids.add(biome);
        var palette=new PalettedContainerFactory(Strategy.createForBlockStates(Block.BLOCK_STATE_REGISTRY),
            Blocks.AIR.defaultBlockState(),null,Strategy.createForBiomes(ids),biome,null);
        var height=LevelHeightAccessor.create(0,128);
        var uuid=UUID.fromString("01234567-89ab-4cde-8123-456789abcdef");
        int caseIndex=0;
        for(boolean enabled:new boolean[]{false,true}) for(boolean soul:new boolean[]{false,true})
            for(boolean restricted:new boolean[]{false,true}) {
                server.enabled=enabled;
                bind.invoke(Blocks.BEDROCK.builtInRegistryHolder(),soul ? List.of(BlockTags.SOUL_FIRE_BASE_BLOCKS) : List.of());
                var chunks=new HashMap<ChunkPos,ProtoChunk>();
                for(int cx=0;cx<=1;cx++) {
                    var chunk=new ProtoChunk(new ChunkPos(cx,0),UpgradeData.EMPTY,height,palette,null);
                    chunk.setPersistedStatus(ChunkStatus.TERRAIN);
                    for(int y=0;y<8;y++)for(int z=0;z<16;z++)for(int x=0;x<16;x++)
                        chunk.getSection(0).setBlockState(x,y,z,Blocks.STONE.defaultBlockState(),false);
                    chunks.put(new ChunkPos(cx,0),chunk);
                }
                chunks.get(new ChunkPos(0,0)).getSection(0).setBlockState(15,10,8,Blocks.END_STONE.defaultBlockState(),false);
                for(var chunk:chunks.values())Heightmap.primeHeightmaps(chunk,EnumSet.of(
                    Heightmap.Types.WORLD_SURFACE,Heightmap.Types.OCEAN_FLOOR,
                    Heightmap.Types.MOTION_BLOCKING,Heightmap.Types.MOTION_BLOCKING_NO_LEAVES));
                var world=(WorldGenLevel)Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
                    new Class[]{WorldGenLevel.class},(object,method,a)->switch(method.getName()) {
                        case "getMinY" -> 0;
                        case "getLevel" -> server;
                        case "getBlockState" -> {
                            var pos=(BlockPos)a[0];
                            yield chunks.get(new ChunkPos(pos.getX()>>4,pos.getZ()>>4)).getBlockState(pos);
                        }
                        case "setBlockAndUpdate" -> {
                            var pos=(BlockPos)a[0]; var cp=new ChunkPos(pos.getX()>>4,pos.getZ()>>4);
                            if(pos.getY()<0||pos.getY()>=128||(restricted&&cp.x()!=0))yield false;
                            var state=(BlockState)a[1];
                            chunks.get(cp).setBlockState(pos,state,3);
                            var post=state.getPostProcessPos((BlockGetter)object,pos);
                            if(post!=null)chunks.get(new ChunkPos(post.getX()>>4,post.getZ()>>4)).markPosForPostProcessing(post);
                            yield true;
                        }
                        case "addFreshEntity" -> {
                            var crystal=(EndCrystal)a[0]; crystal.setUUID(uuid);
                            var pos=crystal.blockPosition();
                            chunks.get(new ChunkPos(pos.getX()>>4,pos.getZ()>>4)).addEntity(crystal);
                            yield true;
                        }
                        default -> throw new UnsupportedOperationException(method.toString());
                    });
                var feature=new EndSpikeFeature(List.of(new EndSpikeFeature.EndSpike(15,8,2,76,true)),
                    true,Optional.of(new BlockPos(3,9,-11)));
                var random=new WorldgenRandom(new XoroshiroRandomSource(42));
                boolean placed=feature.place(world,null,random,new BlockPos(15,0,8));
                var entities=chunks.get(new ChunkPos(0,0)).getEntities();
                if(!entities.isEmpty())NbtIo.write(entities.getFirst(),Path.of(args[0]).resolve(caseIndex+".nbt"));
                out.printf("C %d %s %s %s %s %d %d%n",caseIndex++,enabled,soul,restricted,placed,
                    random.nextLong(),entities.size());
                for(int z=6;z<=10;z++)for(int x=13;x<=17;x++) {
                    var chunk=chunks.get(new ChunkPos(x>>4,0));
                    for(int y=0;y<88;y++)out.printf("B %d %d %d %s%n",x,y,z,key(chunk.getBlockState(new BlockPos(x,y,z))));
                    out.printf("H %d %d %d %d %d %d%n",x,z,
                        chunk.getHeight(Heightmap.Types.WORLD_SURFACE,x,z)+1,
                        chunk.getHeight(Heightmap.Types.OCEAN_FLOOR,x,z)+1,
                        chunk.getHeight(Heightmap.Types.MOTION_BLOCKING,x,z)+1,
                        chunk.getHeight(Heightmap.Types.MOTION_BLOCKING_NO_LEAVES,x,z)+1);
                }
                for(var chunk:chunks.values())for(var marks:chunk.getPostProcessing())
                    if(marks!=null&&!marks.isEmpty())throw new AssertionError("unexpected postprocessing");
            }
    }
}
