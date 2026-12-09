import java.lang.reflect.Proxy;
import java.util.*;
import java.util.function.Predicate;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.levelgen.*;
import net.minecraft.world.level.levelgen.blockpredicates.BlockPredicate;
import net.minecraft.world.level.levelgen.feature.HugeFungusFeature;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import net.minecraft.world.level.dimension.LevelStem;

public class HugeFungusOracle {
  static String key(BlockState state) {
    var values=new TreeMap<String,String>();
    state.getValues().forEach(entry->values.put(entry.property().getName(),entry.valueName()));
    var out=new StringBuilder(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString()).append('|');
    values.forEach((name,value)->out.append(name).append('=').append(value).append(';'));
    return out.toString();
  }
  static BlockState initial(int profile,boolean crimson,int baseY,BlockPos pos) {
    int x=pos.getX(),y=pos.getY(),z=pos.getZ();
    if(y<0 || y>=256) return Blocks.VOID_AIR.defaultBlockState();
    if(x==8 && y==baseY-1 && z==8)
      return (profile==1?Blocks.STONE:crimson?Blocks.CRIMSON_NYLIUM:Blocks.WARPED_NYLIUM).defaultBlockState();
    if(profile==2 && y>=baseY && y<baseY+30 && Math.floorMod(x*31+y*17+z*13,31)==0)
      return Blocks.STONE.defaultBlockState();
    if(profile==3 && y>=baseY && y<baseY+30) {
      int value=Math.floorMod(x*31+y*17+z*13,37);
      if(value==0)return Blocks.NETHERRACK.defaultBlockState();
      if(value==1)return Blocks.CRIMSON_ROOTS.defaultBlockState();
      if(value==2)return Blocks.WATER.defaultBlockState();
      if(value==3)return Blocks.LAVA.defaultBlockState();
    }
    return Blocks.AIR.defaultBlockState();
  }
  public static void main(String[] args) {
    var out=System.out;SharedConstants.tryDetectVersion();Bootstrap.bootStrap();
    var dimensions=WorldPresets.createNormalWorldDimensions(VanillaRegistries.createWorldLookup());
    var generator=dimensions.get(LevelStem.NETHER).orElseThrow().generator();
    out.println("DEPTH "+generator.getGenDepth());
    for(var block:List.of(Blocks.AIR,Blocks.VOID_AIR,Blocks.STONE,Blocks.NETHERRACK,
        Blocks.CRIMSON_ROOTS,Blocks.WATER,Blocks.LAVA,Blocks.NETHER_WART_BLOCK))
      out.printf("R %s %s%n",BuiltInRegistries.BLOCK.getKey(block),block.defaultBlockState().canBeReplaced());
    for(boolean crimson:new boolean[]{false,true})for(boolean planted:new boolean[]{false,true})
      for(int profile=0;profile<5;profile++)for(boolean limited:new boolean[]{false,true})
        for(long seed:new long[]{0,8,10,12,42,-1}) {
          int baseY=profile==4?252:64;
          int currentProfile=profile;
          var blocks=new HashMap<BlockPos,BlockState>();var events=new ArrayList<String>();
          var world=(WorldGenLevel)Proxy.newProxyInstance(WorldGenLevel.class.getClassLoader(),
            new Class[]{WorldGenLevel.class},(obj,method,a)->{
              var pos=(BlockPos)a[0];
              var state=blocks.getOrDefault(pos,initial(currentProfile,crimson,baseY,pos));
              boolean writable=pos.getY()>=0 && pos.getY()<256
                && (!limited || (pos.getX()>=8 && pos.getX()<=9 && pos.getZ()>=8 && pos.getZ()<=9));
              return switch(method.getName()) {
                case "getBlockState" -> state;
                case "isStateAtPosition" -> ((Predicate<BlockState>)a[1]).test(state);
                case "isEmptyBlock" -> state.isAir();
                case "setBlock", "setBlockAndUpdate" -> {
                  var replacement=(BlockState)a[1];
                  String kind=method.getName().equals("setBlockAndUpdate")?"update":((int)a[2]==260?"clear":"vine");
                  events.add("W "+kind+" "+pos.getX()+" "+pos.getY()+" "+pos.getZ()+" "+key(replacement)+" "+writable);
                  if(writable)blocks.put(pos.immutable(),replacement);
                  yield writable;
                }
                case "destroyBlock" -> {
                  events.add("D "+pos.getX()+" "+pos.getY()+" "+pos.getZ()+" "+writable);
                  if(writable)blocks.put(pos.immutable(),Blocks.AIR.defaultBlockState());
                  yield writable;
                }
                default -> throw new UnsupportedOperationException(method.toString());
              };
            });
          var feature=new HugeFungusFeature(
            (crimson?Blocks.CRIMSON_NYLIUM:Blocks.WARPED_NYLIUM).defaultBlockState(),
            (crimson?Blocks.CRIMSON_STEM:Blocks.WARPED_STEM).defaultBlockState(),
            (crimson?Blocks.NETHER_WART_BLOCK:Blocks.WARPED_WART_BLOCK).defaultBlockState(),
            Blocks.SHROOMLIGHT.defaultBlockState(),
            BlockPredicate.matchesBlocks(Blocks.STONE,Blocks.NETHERRACK),planted);
          var random=new WorldgenRandom(new XoroshiroRandomSource(seed));
          boolean result=feature.place(world,generator,random,new BlockPos(8,baseY,8));
          out.printf("C %s %s %d %s %d %s %d%n",crimson,planted,profile,limited,seed,result,random.nextLong());
          for(var event:events)out.println(event);
        }
  }
}
