import java.lang.reflect.*;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.tags.BlockTags;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.*;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.feature.SimpleBlockFeature;
import net.minecraft.world.level.levelgen.feature.stateproviders.BlockStateProvider;

public class NetherPlantOracle {
 public static void main(String[] args)throws Exception {
  var out=System.out;SharedConstants.tryDetectVersion();Bootstrap.bootStrap();
  var bind=Holder.Reference.class.getDeclaredMethod("bindTags",Collection.class);bind.setAccessible(true);
  var tags=List.of(BlockTags.SUPPORTS_CRIMSON_ROOTS,BlockTags.SUPPORTS_WARPED_ROOTS,
    BlockTags.SUPPORTS_NETHER_SPROUTS,BlockTags.SUPPORTS_CRIMSON_FUNGUS,BlockTags.SUPPORTS_WARPED_FUNGUS);
  var plants=List.of(Blocks.CRIMSON_ROOTS,Blocks.WARPED_ROOTS,Blocks.NETHER_SPROUTS,Blocks.CRIMSON_FUNGUS,Blocks.WARPED_FUNGUS,Blocks.BASALT);
  var supports=List.of(Blocks.AIR,Blocks.STONE,Blocks.NETHERRACK,Blocks.CRIMSON_NYLIUM,Blocks.WARPED_NYLIUM,Blocks.SOUL_SOIL);
  for(var plant:plants){var state=plant.defaultBlockState();
   out.printf("E %s %s %s %s%n",BuiltInRegistries.BLOCK.getKey(plant),state.hasBlockEntity(),PoiTypes.hasPoi(state),state.getPostProcessPos(null,BlockPos.ZERO)!=null);
   for(var support:supports)for(int mask:new int[]{0,1,2,4,8,16,31}){
    var enabled=new ArrayList<net.minecraft.tags.TagKey<Block>>();
    for(int i=0;i<tags.size();i++)if((mask&(1<<i))!=0)enabled.add(tags.get(i));
    bind.invoke(support.builtInRegistryHolder(),enabled);
    var pos=new BlockPos(8,8,8);var writes=new ArrayList<String>();
    var world=(WorldGenLevel)Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),new Class[]{WorldGenLevel.class},(object,method,a)->{
     if(method.getName().equals("getBlockState"))return ((BlockPos)a[0]).equals(pos.below())?support.defaultBlockState():Blocks.AIR.defaultBlockState();
     if(method.getName().equals("setBlock")){writes.add(BuiltInRegistries.BLOCK.getKey(((net.minecraft.world.level.block.state.BlockState)a[1]).getBlock()).toString()+":"+a[2]);return true;}
     throw new UnsupportedOperationException(method.toString());
    });
    var random=new WorldgenRandom(new XoroshiroRandomSource(42));
    boolean result=new SimpleBlockFeature(Holder.direct(BlockStateProvider.of(plant)),false).place(world,null,random,pos);
    out.printf("C %s %s %d %s %s %d%n",BuiltInRegistries.BLOCK.getKey(plant),BuiltInRegistries.BLOCK.getKey(support),mask,result,writes.isEmpty()?"-":writes.get(0),random.nextLong());
    bind.invoke(support.builtInRegistryHolder(),List.of());
   }
  }
 }
}
